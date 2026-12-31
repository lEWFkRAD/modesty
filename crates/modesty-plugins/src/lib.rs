//! MCP client support (stdio + Streamable HTTP) and plugin registry
//! with scoped `secret://` injection.

use std::time::Duration;

pub mod cua_telemetry;
mod http;
mod registry;
mod stdio;
mod types;

#[cfg(test)]
mod tests;

pub use cua_telemetry::{
    finalize_cua_clocks, is_cua_tool, parse_cua_timings, CuaClockSample, CuaTelemetryRecord,
};
pub use http::McpHttpClient;
pub use registry::{compact_tool_schema, McpClient, PluginRegistry};
pub use stdio::McpStdioClient;
pub use types::{
    PluginManifest, PluginOAuthConfig, PluginStatusInfo, PluginToolDef, PluginTransport,
    THIS_PROGRAM,
};

/// How long one request to a plugin may take. A call to a plugin that is still starting waits
/// for it at most this long.
pub const MCP_STDIO_RPC_TIMEOUT: Duration = Duration::from_secs(30);
pub(crate) const MCP_HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
pub(crate) const MCP_HTTP_REQUEST_TIMEOUT: Duration = Duration::from_secs(45);
pub(crate) const MAX_MCP_MESSAGE_BYTES: usize = 4 * 1024 * 1024;
