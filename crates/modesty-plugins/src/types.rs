use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;

// ---------------------------------------------------------------------------
// Manifest types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum PluginTransport {
    #[default]
    Stdio,
    Http,
}

/// As a manifest's `command`: this very program. A path would go stale with the next update, or
/// when somebody moves the app.
pub const THIS_PROGRAM: &str = "@modesty";

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PluginOAuthConfig {
    pub token_endpoint: String,
    pub client_id: String,
    #[serde(default)]
    pub token_endpoint_auth_method: String,
    #[serde(default)]
    pub resource: Option<String>,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub expires_at: Option<i64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PluginManifest {
    pub name: String,
    #[serde(default)]
    pub transport: PluginTransport,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub secret_scopes: Vec<String>,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// When `true`, this plugin's tool schemas are eagerly included in every turn's `tools`
    /// array rather than deferred to the compact catalog + `mcp_plugin` tool.
    #[serde(default)]
    pub eager: bool,
    /// Optional working directory for stdio MCP processes (supports `~` expansion).
    #[serde(default)]
    pub cwd: Option<String>,
    /// Optional closed allowlist of MCP tool names to expose from this plugin.
    /// When non-empty, only listed tools are registered and callable.
    #[serde(default)]
    pub tools_include: Vec<String>,
    /// Optional list of tool names explicitly classified as read-only (in addition to
    /// MCP `annotations.readOnlyHint == true`). Unknown tools fail closed as mutating.
    #[serde(default)]
    pub read_only_tools: Vec<String>,
    /// Optional built-in connector template ID (e.g. "mail", "cloudflare", "stripe", "custom_http").
    #[serde(default)]
    pub connector_id: Option<String>,
    /// Optional OAuth 2.1 metadata (for remote MCP connectors authenticated via browser sign-in).
    /// Tokens themselves are NEVER stored here — they live in `vault.enc` as `secret://<scope>/oauth_*`.
    #[serde(default)]
    pub oauth: Option<PluginOAuthConfig>,
    /// When `true`, forward the host's `SSH_AUTH_SOCK` into the stdio plugin process.
    /// Defaults to `false` so plugins cannot use the operator's ssh-agent unless explicitly opted in.
    #[serde(default)]
    pub allow_ssh_agent: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginToolDef {
    pub plugin: String,
    pub name: String,
    pub qualified_name: String,
    pub description: String,
    pub input_schema: Value,
    #[serde(default)]
    pub read_only: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginStatusInfo {
    pub manifest: PluginManifest,
    pub connected: bool,
    pub tool_count: usize,
    pub read_only_count: usize,
    pub write_count: usize,
    pub last_error: Option<String>,
}

impl PluginManifest {
    /// This program as a plugin works in the same data folder as the gateway, wherever that
    /// folder is today: a portable copy can move between two starts.
    pub fn in_data_dir_of(mut self, plugins_dir: &std::path::Path) -> Self {
        if self.command == THIS_PROGRAM {
            if let Some(data_dir) = plugins_dir.parent() {
                self.env.insert(
                    "MODESTY_DATA_DIR".to_string(),
                    data_dir.to_string_lossy().to_string(),
                );
            }
        }
        self
    }
}

impl PluginToolDef {
    pub(crate) fn new(plugin: &str, tool: &Value) -> Self {
        let name = tool
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let description = tool
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let input_schema = tool
            .get("inputSchema")
            .cloned()
            .unwrap_or(json!({"type": "object"}));
        let read_only = tool
            .get("annotations")
            .and_then(|a| a.get("readOnlyHint"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let qualified_name = format!("mcp__{}__{}", plugin, name);
        PluginToolDef {
            plugin: plugin.to_string(),
            name,
            qualified_name,
            description,
            input_schema,
            read_only,
        }
    }
}
