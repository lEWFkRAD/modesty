use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use serde_json::{json, Value};
use tokio::sync::{watch, Mutex as AsyncMutex};

use modesty_secrets::SecretVault;

use crate::cua_telemetry::{self, finalize_cua_clocks, is_cua_tool, CuaClockSample};
use crate::http::McpHttpClient;
use crate::stdio::McpStdioClient;
use crate::types::{PluginManifest, PluginStatusInfo, PluginToolDef, PluginTransport};

// ---------------------------------------------------------------------------
// Unified client
// ---------------------------------------------------------------------------

pub enum McpClient {
    Stdio(Box<McpStdioClient>),
    Http(McpHttpClient),
}

impl McpClient {
    pub async fn initialize(&mut self) -> Result<Value> {
        match self {
            McpClient::Stdio(c) => c.initialize().await,
            McpClient::Http(c) => c.initialize().await,
        }
    }

    pub async fn list_tools(&mut self) -> Result<Vec<PluginToolDef>> {
        match self {
            McpClient::Stdio(c) => c.list_tools().await,
            McpClient::Http(c) => c.list_tools().await,
        }
    }

    pub async fn call_tool(&mut self, name: &str, arguments: Value) -> Result<String> {
        match self {
            McpClient::Stdio(c) => c.call_tool(name, arguments).await,
            McpClient::Http(c) => c.call_tool(name, arguments).await,
        }
    }

    /// Plugin/server name owning this client (trusted metadata, never LLM arguments).
    pub fn plugin_name(&self) -> &str {
        match self {
            McpClient::Stdio(c) => &c.plugin_name,
            McpClient::Http(c) => &c.plugin,
        }
    }

    /// Execute a tool call and return any server-reported six-clock CUA timings alongside
    /// the formatted result text.
    pub async fn call_tool_with_timings(
        &mut self,
        name: &str,
        arguments: Value,
    ) -> (Result<String>, Option<CuaClockSample>) {
        match self {
            McpClient::Stdio(c) => c.call_tool_with_timings(name, arguments).await,
            McpClient::Http(c) => c.call_tool_with_timings(name, arguments).await,
        }
    }

    pub async fn shutdown(&mut self) {
        if let McpClient::Stdio(c) = self {
            c.shutdown().await;
        }
    }
}

// ---------------------------------------------------------------------------
// Registry
// ---------------------------------------------------------------------------

pub struct PluginRegistry {
    manifests: Vec<PluginManifest>,
    clients: HashMap<String, Arc<AsyncMutex<McpClient>>>,
    pub(crate) tools: Vec<PluginToolDef>,
    errors: HashMap<String, String>,
    /// Plugins whose first connection attempt has not finished yet.
    starting: watch::Sender<BTreeSet<String>>,
}

/// A prepared connection snapshot: manifest plus its resolved secrets, safe to
/// use after both `plugins.lock()` and `vault.read()` have been dropped.
pub type PreparedConnection = (PluginManifest, BTreeMap<String, String>);
/// Early-exit result for a manifest that never reached a handshake.
pub type EarlyConnectionResult = (String, Result<usize, String>);

impl Default for PluginRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginRegistry {
    pub fn new() -> Self {
        Self {
            manifests: Vec::new(),
            clients: HashMap::new(),
            tools: Vec::new(),
            errors: HashMap::new(),
            starting: watch::Sender::new(BTreeSet::new()),
        }
    }

    pub fn load_manifests_from_dir(dir: impl AsRef<Path>) -> Result<Vec<PluginManifest>> {
        let dir = dir.as_ref();
        let mut manifests = Vec::new();
        if !dir.exists() {
            return Ok(manifests);
        }
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let path: PathBuf = entry.path();
            let manifest_path = if path.is_dir() {
                path.join("manifest.toml")
            } else {
                path.clone()
            };
            if !manifest_path.exists()
                || manifest_path
                    .extension()
                    .map(|e| e != "toml")
                    .unwrap_or(true)
            {
                continue;
            }
            let text = std::fs::read_to_string(&manifest_path)
                .with_context(|| format!("reading {}", manifest_path.display()))?;
            let manifest: PluginManifest = toml::from_str(&text)
                .with_context(|| format!("parsing {}", manifest_path.display()))?;
            manifests.push(manifest.in_data_dir_of(dir));
        }
        manifests.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(manifests)
    }

    pub fn register_manifest(&mut self, manifest: PluginManifest) {
        self.manifests.retain(|m| m.name != manifest.name);
        self.manifests.push(manifest);
        self.manifests.sort_by(|a, b| a.name.cmp(&b.name));
    }

    pub fn replace_manifests(&mut self, mut manifests: Vec<PluginManifest>) {
        manifests.sort_by(|a, b| a.name.cmp(&b.name));
        self.manifests = manifests;
    }

    pub fn record_error(&mut self, plugin: impl Into<String>, err: impl Into<String>) {
        let plugin = plugin.into();
        self.finish_starting(&plugin);
        self.errors.insert(plugin, err.into());
    }

    /// Mark every enabled plugin as starting. Call this before connecting in the background, so
    /// that turns which begin meanwhile know these plugins exist and calls to them can wait.
    pub fn mark_enabled_starting(&mut self) {
        let names = self.manifests.iter().filter(|m| m.enabled);
        self.starting
            .send_replace(names.map(|m| m.name.clone()).collect());
    }

    fn finish_starting(&self, plugin: &str) {
        self.starting.send_if_modified(|s| s.remove(plugin));
    }

    fn is_starting(&self, plugin: &str) -> bool {
        contains_plugin(&self.starting.borrow(), plugin)
    }

    /// Wait up to `limit` while `plugin` (or, with `None`, any plugin) is still starting.
    /// Holds no registry lock while waiting. Returns the plugins that are still starting.
    pub async fn wait_while_starting(
        plugins: &AsyncMutex<Self>,
        plugin: Option<&str>,
        limit: Duration,
    ) -> Vec<String> {
        let mut starting = plugins.lock().await.starting.subscribe();
        let done = starting.wait_for(|s| match plugin {
            Some(name) => !contains_plugin(s, name),
            None => s.is_empty(),
        });
        // Running out of time is a normal result here: the caller gets the names below.
        let _ = tokio::time::timeout(limit, done).await;
        let left = starting.borrow().iter().cloned().collect();
        left
    }

    /// Say why `plugin` has no usable tools, when the registry knows.
    fn unavailable_reason(&self, plugin: &str) -> Option<String> {
        if self.is_starting(plugin) {
            return Some(format!("plugin '{plugin}' is still starting"));
        }
        self.errors
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(plugin))
            .map(|(name, err)| format!("plugin '{name}' failed to start: {err}"))
    }

    pub fn clear_error(&mut self, plugin: &str) {
        self.errors.remove(plugin);
    }

    pub fn last_error(&self, plugin: &str) -> Option<&str> {
        self.errors.get(plugin).map(String::as_str)
    }

    pub fn is_connected(&self, plugin: &str) -> bool {
        self.clients.contains_key(plugin)
    }

    /// Disconnect a plugin client and drop its registered tools while keeping its manifest.
    /// Returns the detached client handle so callers can drop the registry lock before `shutdown().await`.
    pub fn disconnect_plugin(&mut self, name: &str) -> Option<Arc<AsyncMutex<McpClient>>> {
        self.finish_starting(name);
        self.tools.retain(|t| t.plugin != name);
        self.clients.remove(name)
    }

    /// Remove a plugin's manifest, tools, errors, and live client handle.
    /// Returns the detached client handle so callers can drop the registry lock before `shutdown().await`.
    pub fn remove_plugin(&mut self, name: &str) -> Option<Arc<AsyncMutex<McpClient>>> {
        self.finish_starting(name);
        self.manifests.retain(|m| m.name != name);
        self.tools.retain(|t| t.plugin != name);
        self.errors.remove(name);
        self.clients.remove(name)
    }

    /// Snapshot connection state for every registered manifest.
    pub fn plugin_statuses(&self) -> Vec<PluginStatusInfo> {
        self.manifests
            .iter()
            .map(|m| {
                let connected = self.clients.contains_key(&m.name);
                let mut tool_count = 0usize;
                let mut read_only_count = 0usize;
                let mut write_count = 0usize;
                for t in self.tools.iter().filter(|t| t.plugin == m.name) {
                    tool_count += 1;
                    if t.read_only {
                        read_only_count += 1;
                    } else {
                        write_count += 1;
                    }
                }
                PluginStatusInfo {
                    manifest: m.clone(),
                    connected,
                    tool_count,
                    read_only_count,
                    write_count,
                    last_error: self.errors.get(&m.name).cloned(),
                }
            })
            .collect()
    }

    /// Return `true` only when the plugin tool is explicitly marked read-only by
    /// MCP `annotations.readOnlyHint == true` or manifest `read_only_tools`.
    /// Unknown plugins/tools fail closed (`false`).
    pub fn is_tool_read_only(&self, plugin: &str, tool: &str) -> bool {
        if let Some(m) = self.manifests.iter().find(|m| m.name == plugin) {
            if m.read_only_tools.iter().any(|ro| ro == tool) {
                return true;
            }
        }
        self.tools
            .iter()
            .find(|t| t.plugin == plugin && t.name == tool)
            .map(|t| t.read_only)
            .unwrap_or(false)
    }

    /// Prepare connection credentials for a single registered manifest.
    pub fn prepare_single_connection(
        &self,
        name: &str,
        vault: &SecretVault,
    ) -> Result<(PluginManifest, BTreeMap<String, String>), String> {
        let manifest = self
            .manifests
            .iter()
            .find(|m| m.name == name)
            .ok_or_else(|| format!("plugin '{name}' is not registered"))?;
        if !manifest.enabled {
            return Err("disabled".to_string());
        }
        Self::prepare_manifest_env_or_headers(manifest, vault)
    }

    pub fn prepare_manifest_env_or_headers(
        manifest: &PluginManifest,
        vault: &SecretVault,
    ) -> Result<(PluginManifest, BTreeMap<String, String>), String> {
        match manifest.transport {
            PluginTransport::Stdio => {
                Self::resolve_manifest_kv(vault, &manifest.env, &manifest.secret_scopes)
                    .map(|env| (manifest.clone(), env))
            }
            PluginTransport::Http => {
                Self::resolve_manifest_kv(vault, &manifest.headers, &manifest.secret_scopes)
                    .map(|hdrs| (manifest.clone(), hdrs))
            }
        }
    }

    /// Test connecting to a manifest (handshake + `tools/list`), then cleanly shut down the probe client.
    pub async fn test_manifest_connection(
        manifest: &PluginManifest,
        resolved: &BTreeMap<String, String>,
    ) -> Result<Vec<PluginToolDef>, String> {
        let (mut client, tools) = Self::connect_one(manifest, resolved).await?;
        client.shutdown().await;
        Ok(tools)
    }

    fn resolve_manifest_kv(
        vault: &SecretVault,
        entries: &BTreeMap<String, String>,
        allowed_scopes: &[String],
    ) -> Result<BTreeMap<String, String>, String> {
        let mut out = BTreeMap::new();
        for (k, v) in entries {
            if v.starts_with("secret://") {
                let resolved = vault
                    .resolve_handle(v, allowed_scopes)
                    .map_err(|e| e.to_string())?;
                out.insert(k.clone(), resolved);
            } else if let Some(idx) = v.find("secret://") {
                // Support inline handles such as "Bearer secret://firm/token".
                let prefix = &v[..idx];
                let rest = &v[idx..];
                let end = rest.find(|c: char| c.is_whitespace()).unwrap_or(rest.len());
                let handle = &rest[..end];
                let suffix = &rest[end..];
                let resolved = vault
                    .resolve_handle(handle, allowed_scopes)
                    .map_err(|e| e.to_string())?;
                out.insert(k.clone(), format!("{prefix}{resolved}{suffix}"));
            } else {
                out.insert(k.clone(), v.clone());
            }
        }
        Ok(out)
    }

    /// Snapshot enabled manifests with resolved secrets so callers can drop both
    /// `plugins.lock()` and `vault.read()` before running slow MCP handshakes.
    pub fn prepare_enabled_connections(
        &self,
        vault: &SecretVault,
    ) -> (Vec<PreparedConnection>, Vec<EarlyConnectionResult>) {
        let mut ready = Vec::new();
        let mut early_results = Vec::new();
        for manifest in &self.manifests {
            if !manifest.enabled {
                early_results.push((manifest.name.clone(), Err("disabled".to_string())));
                continue;
            }
            let prep = match manifest.transport {
                PluginTransport::Stdio => {
                    Self::resolve_manifest_kv(vault, &manifest.env, &manifest.secret_scopes)
                        .map(|env| (manifest.clone(), env))
                }
                PluginTransport::Http => {
                    Self::resolve_manifest_kv(vault, &manifest.headers, &manifest.secret_scopes)
                        .map(|hdrs| (manifest.clone(), hdrs))
                }
            };
            match prep {
                Err(err) => early_results.push((manifest.name.clone(), Err(err))),
                Ok(pair) => ready.push(pair),
            }
        }
        (ready, early_results)
    }

    /// Connect a single prepared plugin without holding any `PluginRegistry` lock.
    pub async fn connect_prepared(
        manifest: PluginManifest,
        resolved: BTreeMap<String, String>,
    ) -> (String, Result<(McpClient, Vec<PluginToolDef>), String>) {
        let name = manifest.name.clone();
        let res = Self::connect_one(&manifest, &resolved).await;
        (name, res)
    }

    /// Register an already-connected plugin client and its discovered tools under a short lock.
    pub fn register_connected(
        &mut self,
        name: String,
        client: McpClient,
        tools: Vec<PluginToolDef>,
    ) -> usize {
        let count = tools.len();
        self.tools.retain(|t| t.plugin != name);
        self.tools.extend(tools);
        self.errors.remove(&name);
        self.finish_starting(&name);
        self.clients.insert(name, Arc::new(AsyncMutex::new(client)));
        count
    }

    async fn connect_one(
        manifest: &PluginManifest,
        resolved: &BTreeMap<String, String>,
    ) -> Result<(McpClient, Vec<PluginToolDef>), String> {
        let mut client = match manifest.transport {
            PluginTransport::Stdio => {
                let client = McpStdioClient::spawn(manifest, resolved)
                    .await
                    .map_err(|e| e.to_string())?;
                McpClient::Stdio(Box::new(client))
            }
            PluginTransport::Http => {
                let url = manifest
                    .url
                    .clone()
                    .ok_or_else(|| "missing url for http plugin".to_string())?;
                McpClient::Http(McpHttpClient::new(
                    manifest.name.clone(),
                    url,
                    resolved.clone(),
                ))
            }
        };
        client.initialize().await.map_err(|e| e.to_string())?;
        let mut tools = client.list_tools().await.map_err(|e| e.to_string())?;
        if !manifest.tools_include.is_empty() {
            let allowed: HashSet<&str> =
                manifest.tools_include.iter().map(String::as_str).collect();
            tools.retain(|t| allowed.contains(t.name.as_str()));
        }
        if !manifest.read_only_tools.is_empty() {
            let ro_set: HashSet<&str> = manifest
                .read_only_tools
                .iter()
                .map(String::as_str)
                .collect();
            for t in &mut tools {
                if ro_set.contains(t.name.as_str()) {
                    t.read_only = true;
                }
            }
        }
        Ok((client, tools))
    }

    pub fn list_tools(&self) -> Vec<PluginToolDef> {
        self.tools.clone()
    }

    pub fn tool_count(&self) -> usize {
        self.tools.len()
    }

    pub fn list_manifests(&self) -> Vec<PluginManifest> {
        self.manifests.clone()
    }

    /// Return the per-plugin client lock so callers can drop any outer registry lock
    /// before awaiting network or stdio RPC I/O.
    pub fn get_client(&self, plugin: &str) -> Option<Arc<AsyncMutex<McpClient>>> {
        self.clients.get(plugin).cloned()
    }

    /// Resolve a qualified tool name (`mcp__<plugin>__<tool>`) into `(plugin, tool)`.
    /// Checks registered tool specs first, then matches plugin names sorted by descending
    /// length so prefix-overlapping names (e.g. `fs` vs `fs__local`) never misroute.
    pub fn resolve_qualified(&self, qualified_name: &str) -> Result<(String, String)> {
        if let Some(td) = self
            .tools
            .iter()
            .find(|t| t.qualified_name == qualified_name)
        {
            return Ok((td.plugin.clone(), td.name.clone()));
        }
        let prefix = "mcp__";
        let rest = qualified_name
            .strip_prefix(prefix)
            .ok_or_else(|| anyhow!("invalid qualified name '{}'", qualified_name))?;

        let mut names_set: HashSet<&str> = HashSet::new();
        for m in &self.manifests {
            names_set.insert(m.name.as_str());
        }
        for k in self.clients.keys() {
            names_set.insert(k.as_str());
        }
        let mut names: Vec<&str> = names_set.into_iter().collect();
        names.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));

        for name in names {
            let pat = format!("{}__", name);
            if let Some(tool) = rest.strip_prefix(&pat) {
                if !tool.is_empty() {
                    return Ok((name.to_string(), tool.to_string()));
                }
            }
        }
        Err(anyhow!("no plugin found for '{}'", qualified_name))
    }

    pub fn is_tool_allowed(&self, plugin: &str, tool: &str) -> bool {
        if let Some(m) = self.manifests.iter().find(|m| m.name == plugin) {
            if !m.tools_include.is_empty() {
                return m.tools_include.iter().any(|allowed| allowed == tool);
            }
        }
        true
    }

    /// Resolve a qualified tool name and return `(plugin, tool, client_arc)` so callers
    /// can execute the RPC without holding any outer `PluginRegistry` lock.
    pub fn resolve_qualified_client(
        &self,
        qualified_name: &str,
    ) -> Result<(String, String, Arc<AsyncMutex<McpClient>>)> {
        let (plugin, tool) = self.resolve_qualified(qualified_name)?;
        if !self.is_tool_allowed(&plugin, &tool) {
            return Err(anyhow!(
                "tool '{}' on plugin '{}' is not in tools_include allowlist",
                tool,
                plugin
            ));
        }
        let client = self.get_client(&plugin).ok_or_else(|| {
            anyhow!(self
                .unavailable_reason(&plugin)
                .unwrap_or_else(|| format!("plugin '{plugin}' not started")))
        })?;
        Ok((plugin, tool, client))
    }

    /// Invoke a tool on a detached per-plugin client handle without holding any registry lock.
    ///
    /// CUA MCP calls (`is_cua_tool(plugin, tool)`) are timed here and recorded via
    /// [`cua_telemetry::record_cua_call`]: the client supplies `transport_ms` (fallback)
    /// and `total_ms`, while server-reported clocks are taken from `tools/call` result
    /// metadata. Telemetry is best-effort and never changes the returned result.
    pub async fn call_tool_detached(
        client: Arc<AsyncMutex<McpClient>>,
        tool: &str,
        arguments: Value,
    ) -> Result<String> {
        let started = Instant::now();
        let mut guard = client.lock().await;
        let lock_wait = started.elapsed();
        let plugin = guard.plugin_name().to_string();
        let call_started = Instant::now();
        let (out, server_timings) = guard.call_tool_with_timings(tool, arguments).await;
        let call_elapsed = call_started.elapsed();
        if is_cua_tool(&plugin, tool) {
            let server_reported = server_timings.is_some();
            let clocks = finalize_cua_clocks(
                server_timings,
                call_elapsed.as_secs_f64() * 1000.0,
                lock_wait.as_secs_f64() * 1000.0 + call_elapsed.as_secs_f64() * 1000.0,
            );
            cua_telemetry::record_cua_call(&plugin, tool, clocks, server_reported);
        }
        out
    }

    pub async fn call_qualified(
        &mut self,
        qualified_name: &str,
        arguments: Value,
    ) -> Result<String> {
        let (plugin, tool) = self.resolve_qualified(qualified_name)?;
        self.call_tool(&plugin, &tool, arguments).await
    }

    pub async fn call_tool(
        &mut self,
        plugin: &str,
        tool: &str,
        arguments: Value,
    ) -> Result<String> {
        if !self.is_tool_allowed(plugin, tool) {
            return Err(anyhow!(
                "tool '{}' on plugin '{}' is not in tools_include allowlist",
                tool,
                plugin
            ));
        }
        let client = self
            .clients
            .get(plugin)
            .cloned()
            .ok_or_else(|| anyhow!("plugin '{}' not started", plugin))?;
        Self::call_tool_detached(client, tool, arguments).await
    }

    pub async fn shutdown_all(&mut self) {
        let clients: Vec<Arc<AsyncMutex<McpClient>>> =
            self.clients.drain().map(|(_, c)| c).collect();
        for client in clients {
            let mut guard = client.lock().await;
            guard.shutdown().await;
        }
    }

    pub fn openai_tool_specs(&self) -> Vec<Value> {
        self.tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "function": {
                        "name": t.qualified_name,
                        "description": t.description,
                        "parameters": t.input_schema,
                    }
                })
            })
            .collect()
    }

    /// Return compacted OpenAI tool specs (trimming verbose JSON Schema metadata and
    /// long descriptions) optionally filtered to eager plugins (`eager_plugins` allow-list
    /// OR manifests with `eager = true`).
    pub fn openai_tool_specs_compact(&self, eager_plugins: Option<&[String]>) -> Vec<Value> {
        self.tools
            .iter()
            .filter(|t| {
                let Some(allow) = eager_plugins else {
                    return true;
                };
                if allow
                    .iter()
                    .any(|p| p.trim() == "*" || p.trim().eq_ignore_ascii_case("all"))
                {
                    return true;
                }
                if allow
                    .iter()
                    .any(|p| p.trim().eq_ignore_ascii_case(&t.plugin))
                {
                    return true;
                }
                self.manifests
                    .iter()
                    .find(|m| m.name.eq_ignore_ascii_case(&t.plugin))
                    .map(|m| m.eager)
                    .unwrap_or(false)
            })
            .map(|t| {
                json!({
                    "type": "function",
                    "function": {
                        "name": t.qualified_name,
                        "description": compact_text(&t.description, 220),
                        "parameters": compact_tool_schema(&t.input_schema),
                    }
                })
            })
            .collect()
    }

    /// Render a deterministic, sorted 1-line-per-plugin catalog of deferred MCP plugins
    /// (installed plugins that pass `allowed_plugins` and are not already eagerly loaded).
    /// Plugins that are still starting are listed by name, eager ones too: their tools are not
    /// known yet, and `mcp_plugin` waits for them.
    pub fn deferred_plugin_catalog(
        &self,
        allowed_plugins: Option<&[String]>,
        eager_plugins: &[String],
    ) -> String {
        let is_allowed = |plugin: &str| {
            allowed_plugins.is_none_or(|allowed| {
                allowed.iter().any(|p| {
                    p.trim() == "*"
                        || p.trim().eq_ignore_ascii_case("all")
                        || p.trim().eq_ignore_ascii_case(plugin)
                })
            })
        };
        let mut by_plugin: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        let starting = self.starting.borrow();
        for name in starting.iter().filter(|name| is_allowed(name)) {
            by_plugin.insert(name, Vec::new());
        }
        for t in &self.tools {
            if !is_allowed(&t.plugin) {
                continue;
            }
            let is_eager = eager_plugins.iter().any(|p| {
                p.trim() == "*"
                    || p.trim().eq_ignore_ascii_case("all")
                    || p.trim().eq_ignore_ascii_case(&t.plugin)
            }) || self
                .manifests
                .iter()
                .find(|m| m.name.eq_ignore_ascii_case(&t.plugin))
                .map(|m| m.eager)
                .unwrap_or(false);
            if is_eager {
                continue;
            }
            by_plugin
                .entry(t.plugin.as_str())
                .or_default()
                .push(t.name.as_str());
        }
        let mut lines = Vec::with_capacity(by_plugin.len());
        for (plugin, mut tool_names) in by_plugin {
            tool_names.sort_unstable();
            let tools = if starting.contains(plugin) {
                "was still starting, use describe to wait for its tools".to_string()
            } else {
                format!("({}): {}", tool_names.len(), tool_names.join(", "))
            };
            let desc = self
                .manifests
                .iter()
                .find(|m| m.name.eq_ignore_ascii_case(plugin))
                .map(|m| compact_text(&m.description, 110))
                .unwrap_or_default();
            if desc.is_empty() {
                lines.push(format!("- `{plugin}` {tools}"));
            } else {
                lines.push(format!("- `{plugin}` {tools} — {desc}"));
            }
        }
        lines.join("\n")
    }

    /// Return detailed tool schemas for a single plugin (used by `mcp_plugin(action="describe")`).
    pub fn describe_plugin(
        &self,
        plugin_name: &str,
        allowed_plugins: Option<&[String]>,
    ) -> Result<String> {
        let target = plugin_name.trim();
        if target.is_empty() {
            return Err(anyhow!("plugin name is required"));
        }
        if let Some(allowed) = allowed_plugins {
            let allow_all = allowed
                .iter()
                .any(|p| p.trim() == "*" || p.trim().eq_ignore_ascii_case("all"));
            if !allow_all
                && !allowed
                    .iter()
                    .any(|p| p.trim().eq_ignore_ascii_case(target))
            {
                return Err(anyhow!(
                    "plugin '{target}' is not enabled in the active scope"
                ));
            }
        }
        let mut matching: Vec<&PluginToolDef> = self
            .tools
            .iter()
            .filter(|t| t.plugin.eq_ignore_ascii_case(target))
            .collect();
        matching.sort_by(|a, b| a.name.cmp(&b.name));
        if matching.is_empty() {
            if let Some(reason) = self.unavailable_reason(target) {
                return Err(anyhow!(reason));
            }
            let mut avail: Vec<&str> = self
                .tools
                .iter()
                .filter(|t| match allowed_plugins {
                    None => true,
                    Some(allowed) => {
                        allowed
                            .iter()
                            .any(|p| p.trim() == "*" || p.trim().eq_ignore_ascii_case("all"))
                            || allowed
                                .iter()
                                .any(|p| p.trim().eq_ignore_ascii_case(&t.plugin))
                    }
                })
                .map(|t| t.plugin.as_str())
                .collect::<HashSet<_>>()
                .into_iter()
                .collect();
            avail.sort_unstable();
            return Err(anyhow!(
                "no loaded tools for plugin '{target}'. Available plugins: {}",
                avail.join(", ")
            ));
        }
        let payload: Vec<Value> = matching
            .into_iter()
            .map(|t| {
                json!({
                    "plugin": t.plugin,
                    "tool": t.name,
                    "qualified_name": t.qualified_name,
                    "read_only": t.read_only,
                    "description": compact_text(&t.description, 320),
                    "parameters": compact_tool_schema(&t.input_schema),
                })
            })
            .collect();
        Ok(serde_json::to_string_pretty(&payload)?)
    }
}

fn contains_plugin(names: &BTreeSet<String>, plugin: &str) -> bool {
    names.iter().any(|n| n.eq_ignore_ascii_case(plugin))
}

fn compact_text(input: &str, max_chars: usize) -> String {
    let collapsed: String = input.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_chars {
        return collapsed;
    }
    let keep = max_chars.saturating_sub(1);
    let mut out: String = collapsed.chars().take(keep).collect();
    out.push('…');
    out
}

/// Strip noisy JSON Schema metadata (`$schema`, `title`, `examples`, `$id`, `$comment`)
/// while preserving actual parameter names inside `"properties"`, `"$defs"`, `"definitions"`,
/// and `"patternProperties"`, with a recursion depth cap against hostile schemas.
pub fn compact_tool_schema(schema: &Value) -> Value {
    compact_schema_node(schema, 0, false)
}

fn compact_schema_node(node: &Value, depth: usize, in_named_map: bool) -> Value {
    const MAX_SCHEMA_DEPTH: usize = 32;
    if depth >= MAX_SCHEMA_DEPTH {
        return Value::Object(serde_json::Map::new());
    }
    match node {
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                if !in_named_map
                    && matches!(
                        k.as_str(),
                        "$schema" | "title" | "examples" | "$id" | "$comment"
                    )
                {
                    continue;
                }
                if !in_named_map && k == "description" {
                    if let Some(s) = v.as_str() {
                        let limit = if depth == 0 { 200 } else { 140 };
                        let trimmed = compact_text(s, limit);
                        if !trimmed.is_empty() {
                            out.insert(k.clone(), Value::String(trimmed));
                        }
                        continue;
                    }
                }
                let child_is_named_map = !in_named_map
                    && matches!(
                        k.as_str(),
                        "properties" | "$defs" | "definitions" | "patternProperties"
                    );
                out.insert(
                    k.clone(),
                    compact_schema_node(v, depth + 1, child_is_named_map),
                );
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(
            arr.iter()
                .map(|v| compact_schema_node(v, depth + 1, false))
                .collect(),
        ),
        other => other.clone(),
    }
}
