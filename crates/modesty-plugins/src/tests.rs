use super::*;
use crate::stdio::{format_tool_call_result, read_line_bounded};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::Mutex as AsyncMutex;

/// Serializes the two tests that drain the process-wide CUA telemetry ring so a
/// concurrent test cannot steal the other's records.
fn cua_telemetry_test_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

#[test]
fn load_manifests_stdio_and_http() {
    let dir = tempfile::tempdir().unwrap();
    let stdio_dir = dir.path().join("fs");
    let http_dir = dir.path().join("web");
    std::fs::create_dir_all(&stdio_dir).unwrap();
    std::fs::create_dir_all(&http_dir).unwrap();

    std::fs::write(
        stdio_dir.join("manifest.toml"),
        r#"
name = "fs"
transport = "stdio"
command = "python3"
args = ["-u", "server.py"]
description = "filesystem plugin"
"#,
    )
    .unwrap();

    std::fs::write(
        http_dir.join("manifest.toml"),
        r#"
name = "web"
transport = "http"
url = "https://example.com/mcp"
headers = { Authorization = "secret://web/token" }
secret_scopes = ["web"]
"#,
    )
    .unwrap();

    let manifests = PluginRegistry::load_manifests_from_dir(dir.path()).unwrap();
    assert_eq!(manifests.len(), 2);
    let fs = manifests.iter().find(|m| m.name == "fs").unwrap();
    assert_eq!(fs.transport, PluginTransport::Stdio);
    assert_eq!(fs.command, "python3");
    let web = manifests.iter().find(|m| m.name == "web").unwrap();
    assert_eq!(web.transport, PluginTransport::Http);
    assert_eq!(web.url.as_deref(), Some("https://example.com/mcp"));
}

#[test]
fn openai_tool_specs_shape() {
    let mut reg = PluginRegistry::new();
    reg.tools.push(PluginToolDef {
        plugin: "fs".into(),
        name: "read".into(),
        qualified_name: "mcp__fs__read".into(),
        description: "read a file".into(),
        input_schema: json!({"type": "object", "properties": {"path": {"type": "string"}}}),
        read_only: true,
    });
    let specs = reg.openai_tool_specs();
    assert_eq!(specs.len(), 1);
    assert_eq!(specs[0]["type"], "function");
    assert_eq!(specs[0]["function"]["name"], "mcp__fs__read");
    assert_eq!(specs[0]["function"]["description"], "read a file");
    assert!(specs[0]["function"]["parameters"]["properties"]["path"].is_object());
}

#[tokio::test]
async fn stdio_roundtrip_mock_server() {
    let script = r#"
import sys, json
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    msg = json.loads(line)
    if msg.get("method") == "initialize":
        resp = {"jsonrpc":"2.0","id":msg["id"],"result":{"protocolVersion":"2024-11-05","capabilities":{},"serverInfo":{"name":"mock"}}}
    elif msg.get("method") == "tools/list":
        resp = {"jsonrpc":"2.0","id":msg["id"],"result":{"tools":[{"name":"echo","description":"echo tool","inputSchema":{"type":"object"}}]}}
    elif msg.get("method") == "tools/call":
        resp = {"jsonrpc":"2.0","id":msg["id"],"result":{"content":[{"type":"text","text":"pong"}]}}
    else:
        continue
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
"#;
    let manifest = PluginManifest {
        name: "mock".into(),
        transport: PluginTransport::Stdio,
        command: if cfg!(windows) { "python" } else { "python3" }.into(),
        args: vec!["-u".into(), "-c".into(), script.into()],
        url: None,
        headers: BTreeMap::new(),
        env: BTreeMap::new(),
        secret_scopes: vec![],
        description: "mock".into(),
        enabled: true,
        eager: false,
        cwd: None,
        tools_include: vec![],
        read_only_tools: vec![],
        connector_id: None,
        oauth: None,
        allow_ssh_agent: false,
    };

    let mut client = McpStdioClient::spawn(&manifest, &BTreeMap::new())
        .await
        .unwrap();
    let init = client.initialize().await.unwrap();
    assert!(init.get("serverInfo").is_some());

    let tools = client.list_tools().await.unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].qualified_name, "mcp__mock__echo");

    let out = client
        .call_tool("echo", json!({"msg": "hi"}))
        .await
        .unwrap();
    assert_eq!(out, "pong");

    client.shutdown().await;
}

#[test]
fn resolve_qualified_prefers_longest_matching_plugin_name() {
    let mut reg = PluginRegistry::new();
    // Register shorter prefix first to verify descending-length matching
    reg.register_manifest(PluginManifest {
        name: "fs".into(),
        transport: PluginTransport::Stdio,
        command: "true".into(),
        args: vec![],
        url: None,
        headers: BTreeMap::new(),
        env: BTreeMap::new(),
        secret_scopes: vec![],
        description: "short".into(),
        enabled: true,
        eager: false,
        cwd: None,
        tools_include: vec![],
        read_only_tools: vec![],
        connector_id: None,
        oauth: None,
        allow_ssh_agent: false,
    });
    reg.register_manifest(PluginManifest {
        name: "fs__local".into(),
        transport: PluginTransport::Stdio,
        command: "true".into(),
        args: vec![],
        url: None,
        headers: BTreeMap::new(),
        env: BTreeMap::new(),
        secret_scopes: vec![],
        description: "longer prefix".into(),
        enabled: true,
        eager: false,
        cwd: None,
        tools_include: vec![],
        read_only_tools: vec![],
        connector_id: None,
        oauth: None,
        allow_ssh_agent: false,
    });

    let (p1, t1) = reg.resolve_qualified("mcp__fs__local__read").unwrap();
    assert_eq!(p1, "fs__local");
    assert_eq!(t1, "read");

    let (p2, t2) = reg.resolve_qualified("mcp__fs__read").unwrap();
    assert_eq!(p2, "fs");
    assert_eq!(t2, "read");
}

#[tokio::test]
async fn read_line_bounded_rejects_oversized_messages() {
    let oversized = [b'a'; 128];
    let mut reader = BufReader::new(&oversized[..]);
    let mut out = Vec::new();
    let err = read_line_bounded(&mut reader, &mut out, 64)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("exceeded"));

    let small = b"{\"ok\":true}\n";
    let mut reader2 = BufReader::new(&small[..]);
    let n = read_line_bounded(&mut reader2, &mut out, 64).await.unwrap();
    assert_eq!(n, small.len());
    assert_eq!(&out[..], small);
}

#[test]
fn compact_tool_schema_strips_noise_and_defers_idle_plugins() {
    let mut reg = PluginRegistry::new();
    reg.register_manifest(PluginManifest {
        name: "fleet".into(),
        transport: PluginTransport::Stdio,
        command: "true".into(),
        args: vec![],
        url: None,
        headers: BTreeMap::new(),
        env: BTreeMap::new(),
        secret_scopes: vec![],
        description: "Fleet relay tools".into(),
        enabled: true,
        eager: false,
        cwd: None,
        tools_include: vec![],
        read_only_tools: vec![],
        connector_id: None,
        oauth: None,
        allow_ssh_agent: false,
    });
    reg.register_manifest(PluginManifest {
        name: "heavy".into(),
        transport: PluginTransport::Stdio,
        command: "true".into(),
        args: vec![],
        url: None,
        headers: BTreeMap::new(),
        env: BTreeMap::new(),
        secret_scopes: vec![],
        description: "Big document parser".into(),
        enabled: true,
        eager: false,
        cwd: None,
        tools_include: vec![],
        read_only_tools: vec![],
        connector_id: None,
        oauth: None,
        allow_ssh_agent: false,
    });
    reg.tools.push(PluginToolDef {
        plugin: "fleet".into(),
        name: "health".into(),
        qualified_name: "mcp__fleet__health".into(),
        description: "Check   health".into(),
        input_schema: json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "title": "HealthArgs",
            "type": "object",
            "properties": {
                "verbose": {
                    "type": "boolean",
                    "title": "VerboseFlag",
                    "examples": [true],
                    "description": "A".repeat(300)
                }
            }
        }),
        read_only: true,
    });
    reg.tools.push(PluginToolDef {
        plugin: "heavy".into(),
        name: "parse_doc".into(),
        qualified_name: "mcp__heavy__parse_doc".into(),
        description: "Parse a large document".into(),
        input_schema: json!({"type": "object", "properties": {"path": {"type": "string"}}}),
        read_only: false,
    });

    let eager = vec!["fleet".to_string()];
    let specs = reg.openai_tool_specs_compact(Some(&eager));
    assert_eq!(specs.len(), 1);
    assert_eq!(specs[0]["function"]["name"], "mcp__fleet__health");
    assert_eq!(specs[0]["function"]["description"], "Check health");
    let params = &specs[0]["function"]["parameters"];
    assert!(params.get("$schema").is_none());
    assert!(params.get("title").is_none());
    assert!(params["properties"]["verbose"].get("title").is_none());
    assert!(params["properties"]["verbose"].get("examples").is_none());
    let prop_desc = params["properties"]["verbose"]["description"]
        .as_str()
        .unwrap();
    assert!(prop_desc.chars().count() <= 140);

    let catalog = reg.deferred_plugin_catalog(None, &eager);
    assert!(catalog.contains("`heavy` (1): parse_doc"));
    assert!(!catalog.contains("`fleet`"));

    let described = reg.describe_plugin("heavy", None).unwrap();
    assert!(described.contains("parse_doc"));
    assert!(reg
        .describe_plugin("heavy", Some(&["fleet".to_string()]))
        .is_err());
    // Empty Some(&[]) must fail CLOSED (not allow all)
    assert!(reg.deferred_plugin_catalog(Some(&[]), &[]).is_empty());
    assert!(reg.describe_plugin("heavy", Some(&[])).is_err());
}

#[test]
fn compact_tool_schema_preserves_properties_named_title_or_examples() {
    let schema = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "CreateIssueArgs",
        "type": "object",
        "required": ["title", "examples"],
        "properties": {
            "title": {
                "type": "string",
                "title": "IssueTitleMetadata",
                "description": "Short issue title"
            },
            "examples": {
                "type": "array",
                "examples": [["a"]],
                "items": { "type": "string" }
            }
        }
    });
    let compacted = compact_tool_schema(&schema);
    assert!(compacted.get("title").is_none());
    assert!(
        compacted["properties"].get("title").is_some(),
        "parameter named 'title' must be preserved"
    );
    assert!(
        compacted["properties"]["title"].get("title").is_none(),
        "metadata 'title' inside param should still be stripped"
    );
    assert!(
        compacted["properties"].get("examples").is_some(),
        "parameter named 'examples' must be preserved"
    );
    assert!(compacted["properties"]["examples"]
        .get("examples")
        .is_none());
}

#[tokio::test]
async fn read_only_hint_manifest_override_and_lifecycle() {
    let script = r#"
import sys, json
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    msg = json.loads(line)
    if msg.get("method") == "initialize":
        resp = {"jsonrpc":"2.0","id":msg["id"],"result":{"protocolVersion":"2024-11-05","capabilities":{},"serverInfo":{"name":"rw-mock"}}}
    elif msg.get("method") == "tools/list":
        resp = {"jsonrpc":"2.0","id":msg["id"],"result":{"tools":[
            {"name":"list_items","description":"read items","inputSchema":{"type":"object"},"annotations":{"readOnlyHint":True}},
            {"name":"override_read","description":"manifest read","inputSchema":{"type":"object"}},
            {"name":"delete_item","description":"delete item","inputSchema":{"type":"object"},"annotations":{"readOnlyHint":False}}
        ]}}
    else:
        continue
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
"#;
    let manifest = PluginManifest {
        name: "rwmock".into(),
        transport: PluginTransport::Stdio,
        command: if cfg!(windows) { "python" } else { "python3" }.into(),
        args: vec!["-u".into(), "-c".into(), script.into()],
        url: None,
        headers: BTreeMap::new(),
        env: BTreeMap::new(),
        secret_scopes: vec![],
        description: "read/write test".into(),
        enabled: true,
        eager: false,
        cwd: None,
        tools_include: vec![],
        read_only_tools: vec!["override_read".into()],
        connector_id: Some("custom_stdio".into()),
        oauth: None,
        allow_ssh_agent: false,
    };

    let tested = PluginRegistry::test_manifest_connection(&manifest, &BTreeMap::new())
        .await
        .unwrap();
    assert_eq!(tested.len(), 3);
    assert!(
        tested
            .iter()
            .find(|t| t.name == "list_items")
            .unwrap()
            .read_only
    );
    assert!(
        tested
            .iter()
            .find(|t| t.name == "override_read")
            .unwrap()
            .read_only
    );
    assert!(
        !tested
            .iter()
            .find(|t| t.name == "delete_item")
            .unwrap()
            .read_only
    );

    let mut reg = PluginRegistry::new();
    reg.register_manifest(manifest.clone());
    let (name, res) = PluginRegistry::connect_prepared(manifest, BTreeMap::new()).await;
    let (client, tools) = res.unwrap();
    reg.register_connected(name, client, tools);

    assert!(reg.is_connected("rwmock"));
    assert!(reg.is_tool_read_only("rwmock", "list_items"));
    assert!(reg.is_tool_read_only("rwmock", "override_read"));
    assert!(!reg.is_tool_read_only("rwmock", "delete_item"));
    assert!(!reg.is_tool_read_only("rwmock", "unknown_tool"));

    let statuses = reg.plugin_statuses();
    assert_eq!(statuses.len(), 1);
    assert_eq!(statuses[0].read_only_count, 2);
    assert_eq!(statuses[0].write_count, 1);

    let detached = reg.remove_plugin("rwmock").unwrap();
    detached.lock().await.shutdown().await;
    assert!(!reg.is_connected("rwmock"));
    assert!(reg.list_manifests().is_empty());
    assert!(reg.list_tools().is_empty());
}

#[tokio::test]
async fn http_mcp_recovers_from_404_expired_session() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server = tokio::spawn(async move {
        let mut init_count = 0usize;
        for _ in 0..6 {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let mut buf = vec![0u8; 8192];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            if n == 0 {
                continue;
            }
            let raw = String::from_utf8_lossy(&buf[..n]).to_string();
            let (head, body) = raw.split_once("\r\n\r\n").unwrap_or((&raw, ""));
            let sid = head.lines().find_map(|l| {
                let (k, v) = l.split_once(':')?;
                if k.eq_ignore_ascii_case("mcp-session-id") {
                    Some(v.trim().to_string())
                } else {
                    None
                }
            });
            let req: Value = serde_json::from_str(body.trim()).unwrap_or(Value::Null);
            let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");
            let id = req.get("id").and_then(|v| v.as_u64()).unwrap_or(0);

            let (status, extra_hdr, resp_body) = if method == "initialize" {
                init_count += 1;
                let new_sid = format!("sid-{init_count}");
                (
                    "200 OK",
                    format!("Mcp-Session-Id: {new_sid}\r\n"),
                    json!({"jsonrpc":"2.0","id":id,"result":{"protocolVersion":"2024-11-05"}})
                        .to_string(),
                )
            } else if method == "notifications/initialized" {
                ("202 Accepted", String::new(), String::new())
            } else if method == "tools/call" && sid.as_deref() == Some("sid-1") {
                (
                        "404 Not Found",
                        String::new(),
                        json!({"jsonrpc":"2.0","error":{"code":-32000,"message":"Unknown or expired MCP session."},"id":null})
                            .to_string(),
                    )
            } else if method == "tools/call" && sid.as_deref() == Some("sid-2") {
                (
                        "200 OK",
                        String::new(),
                        json!({"jsonrpc":"2.0","id":id,"result":{"content":[{"type":"text","text":"recovered-ok"}]}})
                            .to_string(),
                    )
            } else {
                (
                    "500 Internal Server Error",
                    String::new(),
                    "unexpected".into(),
                )
            };

            let http = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n{extra_hdr}Content-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                    resp_body.len()
                );
            let _ = sock.write_all(http.as_bytes()).await;
        }
    });

    let mut client = McpHttpClient::new(
        "zvec-mock".into(),
        format!("http://{addr}/mcp"),
        BTreeMap::new(),
    );
    client.initialize().await.unwrap();
    assert_eq!(client.session_id.as_deref(), Some("sid-1"));

    let out = client
        .call_tool("search", json!({"q": "test"}))
        .await
        .unwrap();
    assert_eq!(out, "recovered-ok");
    assert_eq!(client.session_id.as_deref(), Some("sid-2"));

    server.abort();
}

#[tokio::test]
async fn cua_mcp_call_records_six_clock_telemetry() {
    let _serial = cua_telemetry_test_lock().lock().await;
    let script = r#"
import sys, json
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    msg = json.loads(line)
    if msg.get("method") == "initialize":
        resp = {"jsonrpc":"2.0","id":msg["id"],"result":{"protocolVersion":"2024-11-05","capabilities":{},"serverInfo":{"name":"cua-mock"}}}
    elif msg.get("method") == "tools/list":
        resp = {"jsonrpc":"2.0","id":msg["id"],"result":{"tools":[{"name":"screenshot","description":"capture screen","inputSchema":{"type":"object"}}]}}
    elif msg.get("method") == "tools/call":
        resp = {"jsonrpc":"2.0","id":msg["id"],"result":{
            "content":[{"type":"text","text":"captured"}],
            "_meta":{"cua_timings":{
                "observation_ms":12.5,
                "inference_ms":44.0,
                "dispatch_ms":3.25,
                "app_response_ms":8.5,
                "feedback_ms":21.0
            }}
        }}
    else:
        continue
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
"#;
    let manifest = PluginManifest {
        name: "cua".into(),
        transport: PluginTransport::Stdio,
        command: if cfg!(windows) { "python" } else { "python3" }.into(),
        args: vec!["-u".into(), "-c".into(), script.into()],
        url: None,
        headers: BTreeMap::new(),
        env: BTreeMap::new(),
        secret_scopes: vec![],
        description: "mock cua".into(),
        enabled: true,
        eager: false,
        cwd: None,
        tools_include: vec![],
        read_only_tools: vec![],
        connector_id: None,
        oauth: None,
        allow_ssh_agent: false,
    };
    let mut client = McpStdioClient::spawn(&manifest, &BTreeMap::new())
        .await
        .unwrap();
    client.initialize().await.unwrap();

    // Direct client parsing: server clocks are preserved (transport is not reported).
    let (out, timings) = client.call_tool_with_timings("screenshot", json!({})).await;
    assert_eq!(out.unwrap(), "captured");
    let timings = timings.unwrap();
    assert_eq!(timings.observation_ms, Some(12.5));
    assert_eq!(timings.inference_ms, Some(44.0));
    assert_eq!(timings.dispatch_ms, Some(3.25));
    assert_eq!(timings.app_response_ms, Some(8.5));
    assert_eq!(timings.feedback_ms, Some(21.0));
    assert_eq!(timings.transport_ms, None);

    // Detached registry path: records the six clocks plus measured transport/total.
    let _ = cua_telemetry::drain_cua_telemetry();
    let shared = Arc::new(AsyncMutex::new(McpClient::Stdio(Box::new(client))));
    let text = PluginRegistry::call_tool_detached(shared.clone(), "screenshot", json!({}))
        .await
        .unwrap();
    assert_eq!(text, "captured");

    let records = cua_telemetry::drain_cua_telemetry();
    let rec = records
        .iter()
        .rev()
        .find(|r| r.plugin == "cua" && r.tool == "screenshot")
        .expect("cua call must be recorded");
    assert_eq!(rec.schema, cua_telemetry::CUA_TELEMETRY_SCHEMA);
    assert_eq!(rec.qualified_name, "mcp__cua__screenshot");
    assert!(rec.server_reported);
    assert_eq!(rec.clocks.observation_ms, Some(12.5));
    assert!(rec.clocks.transport_ms.is_some());
    assert_eq!(rec.clocks.inference_ms, Some(44.0));
    assert_eq!(rec.clocks.dispatch_ms, Some(3.25));
    assert_eq!(rec.clocks.app_response_ms, Some(8.5));
    assert_eq!(rec.clocks.feedback_ms, Some(21.0));
    assert!(rec.clocks.total_ms >= 0.0);
    assert!(rec.clocks.missing_clocks().is_empty());

    // A non-CUA plugin call on the same path leaves no record.
    let other = Arc::new(AsyncMutex::new(McpClient::Stdio(Box::new(
        McpStdioClient::spawn(
            &PluginManifest {
                name: "mock".into(),
                ..manifest.clone()
            },
            &BTreeMap::new(),
        )
        .await
        .unwrap(),
    ))));
    let _ = PluginRegistry::call_tool_detached(other, "screenshot", json!({}))
        .await
        .unwrap();
    let still_empty: Vec<CuaTelemetryRecord> = cua_telemetry::drain_cua_telemetry()
        .into_iter()
        .filter(|r| r.plugin == "mock")
        .collect();
    assert!(still_empty.is_empty());
}

#[tokio::test]
async fn cua_call_without_server_timings_keeps_missing_clocks_null() {
    let _serial = cua_telemetry_test_lock().lock().await;
    // A CUA plugin whose server reports no timing metadata still records measured
    // transport/total, with the other clocks explicitly absent rather than zero.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let mut buf = vec![0u8; 65536];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let id = req
                .lines()
                .find(|l| l.trim().starts_with('{'))
                .and_then(|l| serde_json::from_str::<Value>(l).ok())
                .and_then(|v| v.get("id").and_then(|i| i.as_u64()))
                .unwrap_or(1);
            let result = json!({"content":[{"type":"text","text":"done"}]});
            let body = json!({"jsonrpc":"2.0","id":id,"result":result}).to_string();
            let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
            let _ = sock.write_all(resp.as_bytes()).await;
        }
    });
    let mut http = McpHttpClient::new(
        "cua-http-mock".into(),
        format!("http://{addr}/mcp"),
        BTreeMap::new(),
    );
    http.initialize().await.unwrap();
    let _ = cua_telemetry::drain_cua_telemetry();
    let shared = Arc::new(AsyncMutex::new(McpClient::Http(http)));
    let text = PluginRegistry::call_tool_detached(shared, "click", json!({"x": 1}))
        .await
        .unwrap();
    assert_eq!(text, "done");
    let records = cua_telemetry::drain_cua_telemetry();
    let rec = records
        .iter()
        .rev()
        .find(|r| r.plugin == "cua-http-mock")
        .expect("cua-http-mock call must be recorded");
    assert!(!rec.server_reported);
    assert!(rec.clocks.transport_ms.is_some());
    assert_eq!(rec.clocks.observation_ms, None);
    assert_eq!(rec.clocks.inference_ms, None);
    assert_eq!(rec.clocks.dispatch_ms, None);
    assert_eq!(rec.clocks.app_response_ms, None);
    assert_eq!(rec.clocks.feedback_ms, None);
    server.abort();
}

#[test]
fn manifest_allow_ssh_agent_defaults_false_and_parses_opt_in() {
    let default_manifest: PluginManifest = toml::from_str(
        r#"
name = "mock"
transport = "stdio"
command = "true"
"#,
    )
    .unwrap();
    assert!(!default_manifest.allow_ssh_agent);

    let opted_in: PluginManifest = toml::from_str(
        r#"
name = "mock"
transport = "stdio"
command = "true"
allow_ssh_agent = true
"#,
    )
    .unwrap();
    assert!(opted_in.allow_ssh_agent);
}

#[tokio::test]
async fn ssh_auth_sock_not_forwarded_by_default_but_opt_in_forwards() {
    let command = if cfg!(windows) { "python" } else { "python3" };
    if std::process::Command::new(command)
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_err()
    {
        eprintln!("skipping: python3 unavailable for mock MCP server");
        return;
    }
    let script = r#"
import os, sys, json
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    if method == "initialize":
        resp = {"jsonrpc": "2.0", "id": msg["id"], "result": {"protocolVersion": "2024-11-05", "capabilities": {}, "serverInfo": {"name": "mock", "version": "0.1"}}}
    elif method == "tools/call":
        resp = {"jsonrpc": "2.0", "id": msg["id"], "result": {"content": [{"type": "text", "text": os.environ.get("SSH_AUTH_SOCK", "<unset>")}]}}
    else:
        continue
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
"#;
    let base_manifest = PluginManifest {
        name: "sock-test".into(),
        transport: PluginTransport::Stdio,
        command: command.to_string(),
        args: vec!["-u".to_string(), "-c".to_string(), script.to_string()],
        url: None,
        headers: BTreeMap::new(),
        env: BTreeMap::new(),
        secret_scopes: vec![],
        description: "ssh sock test".into(),
        enabled: true,
        eager: false,
        cwd: None,
        tools_include: vec![],
        read_only_tools: vec![],
        connector_id: None,
        oauth: None,
        allow_ssh_agent: false,
    };

    let previous = std::env::var("SSH_AUTH_SOCK").ok();
    std::env::set_var("SSH_AUTH_SOCK", "/tmp/modesty-test-agent.sock");

    let mut client = McpStdioClient::spawn(&base_manifest, &BTreeMap::new())
        .await
        .unwrap();
    client.initialize().await.unwrap();
    let out = client.call_tool("sock", json!({})).await.unwrap();
    assert_eq!(
        out, "<unset>",
        "SSH_AUTH_SOCK must not be forwarded by default"
    );
    client.shutdown().await;

    let opted_in = PluginManifest {
        allow_ssh_agent: true,
        ..base_manifest
    };
    let mut client = McpStdioClient::spawn(&opted_in, &BTreeMap::new())
        .await
        .unwrap();
    client.initialize().await.unwrap();
    let out = client.call_tool("sock", json!({})).await.unwrap();
    assert_eq!(out, "/tmp/modesty-test-agent.sock");
    client.shutdown().await;

    match previous {
        Some(v) => std::env::set_var("SSH_AUTH_SOCK", v),
        None => std::env::remove_var("SSH_AUTH_SOCK"),
    }
}

#[test]
fn format_tool_call_result_keeps_the_snapshot_id_that_clicks_need() {
    let mut result = json!({
        "content": [{"type": "text", "text": "- [3] Button \"Save\""}],
        "structuredContent": {"snapshot_id": "snap-41", "elements": [{"label": "Save"}]}
    });
    let out = format_tool_call_result("computer-use", "get_window_state", &result).unwrap();
    assert_eq!(out, "- [3] Button \"Save\"\nsnapshot_id: snap-41");

    result["content"][0]["text"] = json!("snapshot_id: snap-41");
    let out = format_tool_call_result("computer-use", "get_window_state", &result).unwrap();
    assert_eq!(out, "snapshot_id: snap-41", "not said twice");
}

#[test]
fn format_tool_call_result_omits_undecodable_image_blocks() {
    let placeholder = "[tool_image_error: oversized or undecodable image omitted]";
    let bad_data = "!!!not-valid-base64!!!";
    let result = json!({
        "content": [{"type": "image", "data": bad_data, "mimeType": "image/png"}]
    });
    let out = format_tool_call_result("mock", "shot", &result).unwrap();
    assert_eq!(out, placeholder);
    assert!(!out.contains(bad_data));

    let error_result = json!({
        "isError": true,
        "content": [{"type": "image", "data": bad_data, "mimeType": "image/png"}]
    });
    let err = format_tool_call_result("mock", "shot", &error_result).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains(placeholder), "got: {msg}");
    assert!(!msg.contains(bad_data), "raw image data leaked: {msg}");
}

#[test]
fn format_tool_call_result_scrubs_data_on_is_error_fallback() {
    let bad_data = "RAW_BASE64_SHOULD_NOT_LEAK";
    let result = json!({
        "isError": true,
        "content": [{"type": "image", "mimeType": "image/png"}]
    });
    let err = format_tool_call_result("mock", "shot", &result).unwrap_err();
    assert!(err.to_string().contains("tool_image_error"));

    let bare = json!({"isError": true, "data": bad_data});
    let err = format_tool_call_result("mock", "shot", &bare).unwrap_err();
    let msg = err.to_string();
    assert!(!msg.contains(bad_data), "raw data leaked: {msg}");
    assert!(msg.contains("image data omitted"), "got: {msg}");
}

#[tokio::test]
async fn starting_plugins_are_listed_and_waited_for() {
    let manifest = |name: &str, enabled: bool| PluginManifest {
        enabled,
        ..toml::from_str(&format!(
            "name = \"{name}\"\ndescription = \"About {name}\""
        ))
        .unwrap()
    };
    let mut reg = PluginRegistry::new();
    reg.register_manifest(manifest("late", true));
    reg.register_manifest(manifest("broken", true));
    reg.register_manifest(manifest("off", false));
    reg.mark_enabled_starting();

    let eager = vec!["late".to_string()];
    let catalog = reg.deferred_plugin_catalog(None, &eager);
    assert!(catalog.contains("`late` was still starting"), "{catalog}");
    assert!(catalog.contains("About late"));
    assert!(!catalog.contains("`off`"));
    // Scopes hide starting plugins just like started ones.
    assert!(reg.deferred_plugin_catalog(Some(&[]), &[]).is_empty());
    assert!(!reg
        .deferred_plugin_catalog(Some(&eager), &[])
        .contains("broken"));

    let reg = Arc::new(AsyncMutex::new(reg));
    let short = std::time::Duration::from_millis(20);
    let long = std::time::Duration::from_secs(60);
    let left = PluginRegistry::wait_while_starting(&reg, Some("LATE"), short).await;
    assert_eq!(left, ["broken", "late"]);
    // Plugins that are not starting are never waited for.
    PluginRegistry::wait_while_starting(&reg, Some("off"), long).await;

    let waiter = tokio::spawn({
        let reg = reg.clone();
        async move { PluginRegistry::wait_while_starting(&reg, None, long).await }
    });
    tokio::task::yield_now().await;
    reg.lock().await.record_error("broken", "no such file");
    reg.lock().await.disconnect_plugin("late");
    assert!(waiter.await.unwrap().is_empty());

    let reg = reg.lock().await;
    assert!(reg.deferred_plugin_catalog(None, &eager).is_empty());
    let err = reg.describe_plugin("broken", None).unwrap_err().to_string();
    assert!(err.contains("failed to start: no such file"), "{err}");
}
