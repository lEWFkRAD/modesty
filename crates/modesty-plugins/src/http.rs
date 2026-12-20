use std::collections::BTreeMap;

use anyhow::{anyhow, Context, Result};
use serde_json::{json, Value};

use crate::cua_telemetry::{parse_cua_timings, CuaClockSample};
use crate::stdio::format_tool_call_result;
use crate::types::PluginToolDef;
use crate::{MAX_MCP_MESSAGE_BYTES, MCP_HTTP_CONNECT_TIMEOUT, MCP_HTTP_REQUEST_TIMEOUT};

// ---------------------------------------------------------------------------
// HTTP client (Streamable HTTP)
// ---------------------------------------------------------------------------

pub struct McpHttpClient {
    pub(crate) plugin: String,
    url: String,
    headers: BTreeMap<String, String>,
    client: reqwest::Client,
    pub(crate) session_id: Option<String>,
    next_id: u64,
}

enum HttpRpcError {
    SessionExpired(anyhow::Error),
    Other(anyhow::Error),
}

impl HttpRpcError {
    fn into_anyhow(self) -> anyhow::Error {
        match self {
            HttpRpcError::SessionExpired(e) | HttpRpcError::Other(e) => e,
        }
    }
}

impl McpHttpClient {
    pub fn new(plugin: String, url: String, headers: BTreeMap<String, String>) -> Self {
        let client = reqwest::Client::builder()
            .user_agent("Modesty/0.1")
            .connect_timeout(MCP_HTTP_CONNECT_TIMEOUT)
            .timeout(MCP_HTTP_REQUEST_TIMEOUT)
            // Disable redirects so secret headers (API keys, Mcp-Session-Id) cannot leak cross-origin.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("build MCP HTTP client");
        Self {
            plugin,
            url,
            headers,
            client,
            session_id: None,
            next_id: 0,
        }
    }

    async fn notify(&self, method: &str) -> Result<()> {
        let body = json!({ "jsonrpc": "2.0", "method": method });
        let mut req = self.client.post(&self.url).json(&body);
        for (k, v) in &self.headers {
            req = req.header(k, v);
        }
        req = req.header("Accept", "application/json, text/event-stream");
        if let Some(sid) = &self.session_id {
            req = req.header("Mcp-Session-Id", sid);
        }
        let _ = req.send().await?;
        Ok(())
    }

    async fn rpc_once(
        &mut self,
        method: &str,
        params: &Value,
    ) -> std::result::Result<Value, HttpRpcError> {
        self.next_id += 1;
        let id = self.next_id;
        let body = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });

        let had_session = self.session_id.is_some();
        let mut req = self.client.post(&self.url).json(&body);
        for (k, v) in &self.headers {
            req = req.header(k, v);
        }
        req = req.header("Accept", "application/json, text/event-stream");
        if let Some(sid) = &self.session_id {
            req = req.header("Mcp-Session-Id", sid);
        }

        let mut resp = req
            .send()
            .await
            .with_context(|| format!("HTTP request to plugin '{}' failed", self.plugin))
            .map_err(HttpRpcError::Other)?;

        let status = resp.status();
        if let Some(sid) = resp
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
        {
            self.session_id = Some(sid.to_string());
        }

        let content_type = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();

        if let Some(cl) = resp.content_length() {
            if cl > MAX_MCP_MESSAGE_BYTES as u64 {
                return Err(HttpRpcError::Other(anyhow!(
                    "HTTP response from plugin '{}' exceeded {} byte limit (Content-Length={})",
                    self.plugin,
                    MAX_MCP_MESSAGE_BYTES,
                    cl
                )));
            }
        }

        if !status.is_success() {
            let mut err_body = Vec::new();
            while let Some(chunk) = resp.chunk().await.unwrap_or(None) {
                let take = chunk.len().min(4096usize.saturating_sub(err_body.len()));
                err_body.extend_from_slice(&chunk[..take]);
                if err_body.len() >= 4096 {
                    break;
                }
            }
            let err = anyhow!(
                "HTTP {} from plugin '{}': {}",
                status,
                self.plugin,
                String::from_utf8_lossy(&err_body).trim()
            );
            if status == reqwest::StatusCode::NOT_FOUND && had_session && method != "initialize" {
                return Err(HttpRpcError::SessionExpired(err));
            }
            return Err(HttpRpcError::Other(err));
        }

        let msg: Value = if content_type.contains("text/event-stream") {
            // Stream-parse SSE incrementally and return as soon as the matching JSON-RPC
            // response `id` arrives (avoids 45s hang on open keep-alive SSE streams).
            let mut line_buf: Vec<u8> = Vec::new();
            let mut data_lines: Vec<String> = Vec::new();
            let mut total_bytes: usize = 0;
            let mut matched: Option<Value> = None;

            let try_flush_event = |data_lines: &mut Vec<String>| -> Option<Value> {
                if data_lines.is_empty() {
                    return None;
                }
                let joined = data_lines.join("\n");
                data_lines.clear();
                let v = serde_json::from_str::<Value>(joined.trim()).ok()?;
                if v.get("method").is_none() && v.get("id").and_then(|x| x.as_u64()) == Some(id) {
                    Some(v)
                } else {
                    None
                }
            };

            while let Some(chunk) = resp
                .chunk()
                .await
                .with_context(|| format!("reading SSE chunk from plugin '{}'", self.plugin))
                .map_err(HttpRpcError::Other)?
            {
                total_bytes = total_bytes.saturating_add(chunk.len());
                if total_bytes > MAX_MCP_MESSAGE_BYTES {
                    return Err(HttpRpcError::Other(anyhow!(
                        "SSE response from plugin '{}' exceeded {} byte limit",
                        self.plugin,
                        MAX_MCP_MESSAGE_BYTES
                    )));
                }
                line_buf.extend_from_slice(&chunk);
                while let Some(nl) = line_buf.iter().position(|&b| b == b'\n') {
                    let raw_line: Vec<u8> = line_buf.drain(..=nl).collect();
                    let line = String::from_utf8_lossy(&raw_line);
                    let line = line.trim_end_matches(['\r', '\n']);
                    if line.is_empty() {
                        if let Some(v) = try_flush_event(&mut data_lines) {
                            matched = Some(v);
                            break;
                        }
                    } else if let Some(d) = line.strip_prefix("data:") {
                        data_lines.push(d.strip_prefix(' ').unwrap_or(d).to_string());
                    }
                }
                if matched.is_some() {
                    break;
                }
            }
            if matched.is_none() {
                if !line_buf.is_empty() {
                    let line = String::from_utf8_lossy(&line_buf);
                    let line = line.trim_end_matches(['\r', '\n']);
                    if let Some(d) = line.strip_prefix("data:") {
                        data_lines.push(d.strip_prefix(' ').unwrap_or(d).to_string());
                    }
                }
                matched = try_flush_event(&mut data_lines);
            }
            matched
                .ok_or_else(|| {
                    anyhow!(
                        "no matching JSON-RPC SSE response (id={id}) from '{}'",
                        self.plugin
                    )
                })
                .map_err(HttpRpcError::Other)?
        } else {
            let mut raw_body: Vec<u8> = Vec::new();
            while let Some(chunk) = resp
                .chunk()
                .await
                .with_context(|| format!("reading HTTP response from plugin '{}'", self.plugin))
                .map_err(HttpRpcError::Other)?
            {
                if raw_body.len().saturating_add(chunk.len()) > MAX_MCP_MESSAGE_BYTES {
                    return Err(HttpRpcError::Other(anyhow!(
                        "HTTP response from plugin '{}' exceeded {} byte limit",
                        self.plugin,
                        MAX_MCP_MESSAGE_BYTES
                    )));
                }
                raw_body.extend_from_slice(&chunk);
            }
            let text = String::from_utf8_lossy(&raw_body);
            serde_json::from_str(&text)
                .with_context(|| format!("invalid JSON response from '{}'", self.plugin))
                .map_err(HttpRpcError::Other)?
        };

        if let Some(err) = msg.get("error").filter(|e| !e.is_null()) {
            return Err(HttpRpcError::Other(anyhow!(
                "RPC error from '{}': {}",
                self.plugin,
                err
            )));
        }
        Ok(msg.get("result").cloned().unwrap_or(Value::Null))
    }

    async fn rpc(&mut self, method: &str, params: Value) -> Result<Value> {
        match self.rpc_once(method, &params).await {
            Ok(v) => Ok(v),
            Err(HttpRpcError::SessionExpired(first_err)) => {
                // Per Streamable HTTP MCP spec, HTTP 404 with an existing Mcp-Session-Id
                // indicates the remote server expired/restarted the session. Clear the stale
                // session ID, re-run initialize once, and retry the original RPC.
                tracing::warn!(
                    "HTTP MCP plugin '{}' session expired ({}); re-initializing and retrying '{}'",
                    self.plugin,
                    first_err,
                    method
                );
                self.session_id = None;
                let init_params = json!({
                    "protocolVersion": "2024-11-05",
                    "capabilities": {},
                    "clientInfo": { "name": "modesty", "version": "0.1.0" },
                });
                self.rpc_once("initialize", &init_params)
                    .await
                    .map_err(HttpRpcError::into_anyhow)
                    .with_context(|| {
                        format!(
                            "re-initializing expired MCP HTTP session for plugin '{}'",
                            self.plugin
                        )
                    })?;
                let _ = self.notify("notifications/initialized").await;
                self.rpc_once(method, &params)
                    .await
                    .map_err(HttpRpcError::into_anyhow)
            }
            Err(HttpRpcError::Other(err)) => Err(err),
        }
    }

    pub async fn initialize(&mut self) -> Result<Value> {
        let params = json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": { "name": "modesty", "version": "0.1.0" },
        });
        let res = self.rpc("initialize", params).await?;
        let _ = self.notify("notifications/initialized").await;
        Ok(res)
    }

    pub async fn list_tools(&mut self) -> Result<Vec<PluginToolDef>> {
        let mut all = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..20 {
            let params = match &cursor {
                Some(c) => json!({ "cursor": c }),
                None => json!({}),
            };
            let result = self.rpc("tools/list", params).await?;
            if let Some(tools) = result.get("tools").and_then(|t| t.as_array()) {
                for t in tools {
                    all.push(PluginToolDef::new(&self.plugin, t));
                }
            }
            cursor = result
                .get("nextCursor")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            if cursor.is_none() {
                break;
            }
        }
        Ok(all)
    }

    pub async fn call_tool(&mut self, name: &str, arguments: Value) -> Result<String> {
        self.call_tool_with_timings(name, arguments).await.0
    }

    /// Execute `tools/call` and also return any six-clock CUA timings the server attached
    /// to its result (`_meta.cua_timings`, `structuredContent.cua_timings`, or top-level).
    pub async fn call_tool_with_timings(
        &mut self,
        name: &str,
        arguments: Value,
    ) -> (Result<String>, Option<CuaClockSample>) {
        let params = json!({ "name": name, "arguments": arguments });
        let result = match self.rpc("tools/call", params).await {
            Ok(result) => result,
            Err(err) => return (Err(err), None),
        };
        let timings = parse_cua_timings(&result);
        let out = format_tool_call_result(&self.plugin, name, &result);
        (out, timings)
    }
}
