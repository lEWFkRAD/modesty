use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use serde_json::{json, Value};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout};

use crate::cua_telemetry::{parse_cua_timings, CuaClockSample};
use crate::types::{PluginManifest, PluginToolDef, THIS_PROGRAM};
use crate::{MAX_MCP_MESSAGE_BYTES, MCP_STDIO_RPC_TIMEOUT};

// ---------------------------------------------------------------------------
// Stdio client
// ---------------------------------------------------------------------------

pub(crate) async fn read_line_bounded<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    out: &mut Vec<u8>,
    max_bytes: usize,
) -> Result<usize> {
    out.clear();
    let mut exceeded = false;
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            if exceeded {
                return Err(anyhow!(
                    "MCP stdio response exceeded {} byte limit",
                    max_bytes
                ));
            }
            return Ok(out.len());
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if exceeded || out.len() + take > max_bytes {
                // Consume through newline so subsequent RPC frames stay aligned.
                reader.consume(take);
                out.clear();
                return Err(anyhow!(
                    "MCP stdio response exceeded {} byte limit",
                    max_bytes
                ));
            }
            out.extend_from_slice(&available[..take]);
            reader.consume(take);
            return Ok(out.len());
        }
        let avail_len = available.len();
        if exceeded || out.len() + avail_len > max_bytes {
            exceeded = true;
            out.clear();
            reader.consume(avail_len);
            continue;
        }
        out.extend_from_slice(available);
        reader.consume(avail_len);
    }
}

pub struct McpStdioClient {
    pub(crate) plugin_name: String,
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

#[cfg(windows)]
fn kill_windows_process_tree(pid: u32) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    if pid == 0 {
        return;
    }
    let _ = std::process::Command::new("taskkill.exe")
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .creation_flags(CREATE_NO_WINDOW)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

impl Drop for McpStdioClient {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(pid) = self.child.id() {
            if pid > 0 && pid <= i32::MAX as u32 {
                unsafe {
                    libc::kill(-(pid as i32), libc::SIGKILL);
                }
            }
        }
        #[cfg(windows)]
        if let Some(pid) = self.child.id() {
            kill_windows_process_tree(pid);
        }
        let _ = self.child.start_kill();
    }
}

impl McpStdioClient {
    pub async fn spawn(
        manifest: &PluginManifest,
        resolved_env: &BTreeMap<String, String>,
    ) -> Result<Self> {
        let mut cmd = if manifest.command == THIS_PROGRAM {
            let program = std::env::current_exe().context("where this program is")?;
            tokio::process::Command::new(program)
        } else {
            tokio::process::Command::new(&manifest.command)
        };
        cmd.args(&manifest.args);
        if let Some(ref raw_cwd) = manifest.cwd {
            let trimmed = raw_cwd.trim();
            if !trimmed.is_empty() {
                let expanded = if let Some(rest) = trimmed
                    .strip_prefix("~/")
                    .or_else(|| trimmed.strip_prefix("~\\"))
                {
                    dirs::home_dir()
                        .map(|h| h.join(rest))
                        .unwrap_or_else(|| PathBuf::from(trimmed))
                } else {
                    PathBuf::from(trimmed)
                };
                cmd.current_dir(expanded);
            }
        }
        // Clear inherited host environment so secret_scopes isolation cannot be bypassed
        // by leaked parent API keys/tokens; forward only minimal OS runtime vars.
        cmd.env_clear();
        for safe_var in [
            "PATH",
            "HOME",
            "USER",
            "LOGNAME",
            "LANG",
            "LC_ALL",
            "TMPDIR",
            "TERM",
            "DISPLAY",
            "XAUTHORITY",
            "XDG_RUNTIME_DIR",
            "DBUS_SESSION_BUS_ADDRESS",
            "MODESTY_REPO_DIR",
            "MODESTY_DATA_DIR",
            // Essential Windows OS runtime vars (Winsock, TLS, Python, AppData, Temp).
            "SYSTEMROOT",
            "WINDIR",
            "COMSPEC",
            "USERPROFILE",
            "USERNAME",
            "USERDOMAIN",
            "HOMEDRIVE",
            "HOMEPATH",
            "APPDATA",
            "LOCALAPPDATA",
            "PROGRAMDATA",
            "TEMP",
            "TMP",
            "PATHEXT",
            "PROCESSOR_ARCHITECTURE",
            "NUMBER_OF_PROCESSORS",
        ] {
            if let Ok(v) = std::env::var(safe_var) {
                cmd.env(safe_var, v);
            }
        }
        if manifest.allow_ssh_agent {
            if let Ok(v) = std::env::var("SSH_AUTH_SOCK") {
                cmd.env("SSH_AUTH_SOCK", v);
            }
        }
        for (k, v) in resolved_env {
            cmd.env(k, v);
        }
        cmd.stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        #[cfg(unix)]
        cmd.process_group(0);
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd
            .spawn()
            .with_context(|| format!("failed to spawn plugin '{}'", manifest.name))?;

        let stdin = child.stdin.take().context("child stdin unavailable")?;
        let stdout = child.stdout.take().context("child stdout unavailable")?;

        Ok(Self {
            plugin_name: manifest.name.clone(),
            child,
            stdin,
            stdout: BufReader::new(stdout),
            next_id: 0,
        })
    }

    async fn rpc(&mut self, method: &str, params: Value) -> Result<Value> {
        self.next_id += 1;
        let id = self.next_id;
        let request = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let mut line = serde_json::to_string(&request)?;
        line.push('\n');

        let plugin_name = self.plugin_name.clone();
        let stdin = &mut self.stdin;
        let stdout = &mut self.stdout;

        tokio::time::timeout(MCP_STDIO_RPC_TIMEOUT, async move {
            stdin.write_all(line.as_bytes()).await?;
            stdin.flush().await?;

            let mut raw = Vec::with_capacity(256);
            loop {
                let n = read_line_bounded(stdout, &mut raw, MAX_MCP_MESSAGE_BYTES).await?;
                if n == 0 {
                    return Err(anyhow!("plugin '{}' stdout closed", plugin_name));
                }
                let text = String::from_utf8_lossy(&raw);
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let msg: Value = match serde_json::from_str(trimmed) {
                    Ok(v) => v,
                    Err(_) => continue, // ignore non-JSON noise
                };
                // Per JSON-RPC 2.0, a response has matching `id` and NO `method` field.
                if msg.get("method").is_none() && msg.get("id").and_then(|v| v.as_u64()) == Some(id)
                {
                    if let Some(err) = msg.get("error").filter(|e| !e.is_null()) {
                        return Err(anyhow!("RPC error from '{}': {}", plugin_name, err));
                    }
                    return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
                }
                // else: notification or server-initiated request, keep reading
            }
        })
        .await
        .map_err(|_| {
            anyhow!(
                "RPC '{}' to plugin '{}' timed out after {}s",
                method,
                self.plugin_name,
                MCP_STDIO_RPC_TIMEOUT.as_secs()
            )
        })?
    }

    async fn notify(&mut self, method: &str) -> Result<()> {
        let msg = json!({ "jsonrpc": "2.0", "method": method });
        let mut line = serde_json::to_string(&msg)?;
        line.push('\n');
        let stdin = &mut self.stdin;
        tokio::time::timeout(MCP_STDIO_RPC_TIMEOUT, async move {
            stdin.write_all(line.as_bytes()).await?;
            stdin.flush().await?;
            Ok::<(), anyhow::Error>(())
        })
        .await
        .map_err(|_| {
            anyhow!(
                "notify '{}' to plugin '{}' timed out after {}s",
                method,
                self.plugin_name,
                MCP_STDIO_RPC_TIMEOUT.as_secs()
            )
        })??;
        Ok(())
    }

    pub async fn initialize(&mut self) -> Result<Value> {
        let params = json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": { "name": "modesty", "version": "0.1.0" },
        });
        let result = self.rpc("initialize", params).await?;
        let _ = self.notify("notifications/initialized").await;
        Ok(result)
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
                    all.push(PluginToolDef::new(&self.plugin_name, t));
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
        let out = format_tool_call_result(&self.plugin_name, name, &result);
        (out, timings)
    }

    pub async fn shutdown(&mut self) {
        #[cfg(unix)]
        if let Some(pid) = self.child.id() {
            if pid > 0 && pid <= i32::MAX as u32 {
                unsafe {
                    libc::kill(-(pid as i32), libc::SIGTERM);
                }
            }
        }
        #[cfg(windows)]
        if let Some(pid) = self.child.id() {
            kill_windows_process_tree(pid);
        }
        let _ = self.child.kill().await;
        let _ = tokio::time::timeout(Duration::from_secs(3), self.child.wait()).await;
    }
}

fn save_mcp_image_block(data_b64: &str, mime_type: &str) -> Option<PathBuf> {
    use base64::Engine as _;
    const MAX_MCP_IMAGE_BYTES: usize = 12 * 1024 * 1024;
    // Fast pre-check on encoded length before allocating
    if data_b64.is_empty() || data_b64.len() > MAX_MCP_IMAGE_BYTES * 2 {
        return None;
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data_b64.trim())
        .ok()?;
    if bytes.is_empty() || bytes.len() > MAX_MCP_IMAGE_BYTES {
        return None;
    }
    let ext = match mime_type.to_ascii_lowercase().as_str() {
        "image/jpeg" | "image/jpg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        _ => "png",
    };
    let dir = dirs::home_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join(".modesty")
        .join("scratch")
        .join("mcp-images");
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join(format!("{}.{}", uuid::Uuid::new_v4(), ext));
    std::fs::write(&path, &bytes).ok()?;
    Some(path)
}

pub(crate) fn format_tool_call_result(plugin: &str, tool: &str, result: &Value) -> Result<String> {
    const IMAGE_ERROR_PLACEHOLDER: &str =
        "[tool_image_error: oversized or undecodable image omitted]";
    let mut text = String::new();
    if let Some(content) = result.get("content").and_then(|c| c.as_array()) {
        for item in content {
            if let Some(t) = item.get("text").and_then(|t| t.as_str()) {
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(t);
            } else if item.get("type").and_then(|v| v.as_str()) == Some("image") {
                if let Some(data_b64) = item.get("data").and_then(|v| v.as_str()) {
                    let mime = item
                        .get("mimeType")
                        .and_then(|v| v.as_str())
                        .unwrap_or("image/png");
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    if let Some(path) = save_mcp_image_block(data_b64, mime) {
                        text.push_str(&format!("[tool_image_path: {}]", path.display()));
                    } else {
                        text.push_str(IMAGE_ERROR_PLACEHOLDER);
                    }
                } else {
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    text.push_str(IMAGE_ERROR_PLACEHOLDER);
                }
            }
        }
    }
    // The computer-use driver takes an element number only together with the id of the snapshot it
    // came from, and gives that id only in the structured part.
    if let Some(id) = result
        .pointer("/structuredContent/snapshot_id")
        .and_then(|v| v.as_str())
        .filter(|id| !text.is_empty() && !text.contains(*id))
    {
        text.push_str(&format!("\nsnapshot_id: {id}"));
    }
    if text.is_empty() {
        // Never dump raw base64 image payloads (including error-only image blocks) into history.
        text = scrub_inline_image_data(result).to_string();
    }
    if result.get("isError").and_then(|v| v.as_bool()) == Some(true) {
        return Err(anyhow!("MCP tool '{}.{}' failed: {}", plugin, tool, text));
    }
    Ok(text)
}

/// Recursively replace inline image `data` payloads with a marker before any
/// fallback stringification so base64 blobs never enter conversation history.
pub(crate) fn scrub_inline_image_data(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                if k == "data" && v.is_string() {
                    out.insert(
                        k.clone(),
                        Value::String("[tool_image_error: image data omitted]".to_string()),
                    );
                } else {
                    out.insert(k.clone(), scrub_inline_image_data(v));
                }
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(scrub_inline_image_data).collect()),
        other => other.clone(),
    }
}
