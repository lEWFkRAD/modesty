//! `modesty ask` with MCP plugins that start late or never. Runs the real binary against a fake
//! engine and fake plugin servers in a scratch dir. Unix only: the fakes are Python scripts.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

/// Answers `initialize` once the file in argv[1] exists, so a test decides when it is ready.
/// Writes its pid to argv[2].
const PLUGIN: &str = r#"
import json, os, sys, time
open(sys.argv[2], "w").write(str(os.getpid()))
for line in sys.stdin:
    m = json.loads(line)
    if "id" not in m:
        continue
    if m["method"] == "initialize":
        while not os.path.exists(sys.argv[1]):
            time.sleep(0.02)
        r = {"protocolVersion": "2024-11-05", "capabilities": {}, "serverInfo": {"name": "fake"}}
    elif m["method"] == "tools/list":
        r = {"tools": [{"name": "echo", "description": "echo", "inputSchema": {"type": "object"},
                        "annotations": {"readOnlyHint": True}}]}
    else:
        r = {"content": [{"type": "text", "text": "pong-from-plugin"}]}
    print(json.dumps({"jsonrpc": "2.0", "id": m["id"], "result": r}), flush=True)
"#;

fn read_request(stream: &TcpStream) -> Option<Value> {
    let mut reader = BufReader::new(stream);
    let mut len = 0usize;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
        if line.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                len = value.trim().parse().ok()?;
            }
        }
    }
    let mut body = vec![0; len];
    reader.read_exact(&mut body).ok()?;
    Some(serde_json::from_slice(&body).unwrap_or(Value::Null))
}

fn reply(mut stream: TcpStream, content_type: &str, body: &str) {
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
}

/// Fake engine. The first streamed request creates `ready_file` and is answered with `call`; the
/// next ones get plain text. Returns its port and the streamed request bodies it saw.
fn fake_engine(ready_file: std::path::PathBuf, call: Value) -> (u16, Arc<Mutex<Vec<Value>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_by_engine = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let Some(body) = read_request(&stream) else {
                continue;
            };
            if body["stream"] != json!(true) {
                let text = json!({"object": "list", "data": [], "choices": [{"index": 0,
                    "message": {"role": "assistant", "content": "ok"}, "finish_reason": "stop"}]});
                reply(stream, "application/json", &text.to_string());
                continue;
            }
            let round = {
                let mut seen = seen_by_engine.lock().unwrap();
                seen.push(body);
                seen.len()
            };
            let (delta, finish) = if round == 1 {
                std::fs::write(&ready_file, "").unwrap();
                let call = json!({"index": 0, "id": "call_1", "type": "function", "function": {
                    "name": call["name"], "arguments": call["arguments"].to_string()}});
                (
                    json!({"role": "assistant", "tool_calls": [call]}),
                    "tool_calls",
                )
            } else {
                (json!({"content": "all done"}), "stop")
            };
            let chunk = |delta: Value, finish: Value| {
                let choice = json!({"index": 0, "delta": delta, "finish_reason": finish});
                json!({"id": "x", "object": "chat.completion.chunk", "model": "m",
                    "choices": [choice]})
            };
            let sse = format!(
                "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                chunk(delta, Value::Null),
                chunk(json!({}), json!(finish))
            );
            reply(stream, "text/event-stream", &sse);
        }
    });
    (port, seen)
}

fn add_plugin(dir: &Path, name: &str, ready_file: &Path, extra: &str) {
    let plugins = dir.join("data/plugins");
    std::fs::create_dir_all(&plugins).unwrap();
    std::fs::write(dir.join("plugin.py"), PLUGIN).unwrap();
    std::fs::write(
        plugins.join(format!("{name}.toml")),
        format!(
            "name = \"{name}\"\ncommand = \"python3\"\nargs = [{:?}, {:?}, {:?}]\n{extra}\n",
            dir.join("plugin.py"),
            ready_file,
            dir.join(format!("{name}.pid")),
        ),
    )
    .unwrap();
}

struct Asked {
    stdout: String,
    stderr: String,
    requests: Vec<Value>,
}

fn ask(dir: &Path, ready_file: &Path, call: Value) -> Asked {
    let (port, seen) = fake_engine(ready_file.to_path_buf(), call);
    std::fs::create_dir_all(dir.join("work")).unwrap();
    let config = dir.join("config.toml");
    // Plugin tools that may write need approval, read-only ones run: a late plugin must be judged
    // by what it really says about its tools.
    std::fs::write(
        &config,
        format!(
            r#"
base_url = "http://127.0.0.1:{port}/v1"
model = "m"
tir_mode = "off"
data_dir = {:?}
cwd = {:?}
bind_addr = "127.0.0.1:0"
hindsight_auto_retain = false
decision_routing_enabled = false
auto_approve = false
telegram_allowed_chat_ids = []
system_prompt = "You are Modesty."

[policy]
auto_apply_verified_diff = false
allowed_workspaces = []
write_file = "confirm"
exec_command = "confirm"
plugin_tool = "confirm"
plugin_tool_read = "auto"
send_message = "confirm"
deny_command_patterns = []
"#,
            dir.join("data"),
            dir.join("work")
        ),
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_modesty"))
        .arg("--config")
        .arg(&config)
        .arg("--data-dir")
        .arg(dir.join("data"))
        .args(["ask", "use the plugin"])
        .env("HOME", dir)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    // The request for a session title carries no tools and is not part of the turn.
    let mut requests = seen.lock().unwrap().clone();
    requests.retain(|r| !tool_names(r).is_empty());
    Asked {
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        requests,
    }
}

fn tool_names(request: &Value) -> Vec<&str> {
    request["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t.pointer("/function/name")?.as_str())
        .collect()
}

/// The plugin becomes ready only after the first model request went out, so this fails when `ask`
/// waits for every plugin, and also when it goes on and loses the late one.
fn late_plugin_is_usable(call: Value, manifest_extra: &str) {
    let tmp = tempfile::tempdir().unwrap();
    let ready = tmp.path().join("ready");
    add_plugin(tmp.path(), "late", &ready, manifest_extra);
    let asked = ask(tmp.path(), &ready, call);
    assert_eq!(asked.requests.len(), 2, "stderr: {}", asked.stderr);
    let first = asked.requests[0]["messages"].to_string();
    assert!(
        first.contains("`late` was still starting"),
        "the model must be told that the plugin exists"
    );
    assert!(tool_names(&asked.requests[0]).contains(&"mcp_plugin"));
    let second = asked.requests[1]["messages"].to_string();
    assert!(second.contains("pong-from-plugin"), "got: {second}");
    assert_eq!(
        asked.requests[0]["tools"], asked.requests[1]["tools"],
        "a changed tool list would make the engine read the whole prompt again"
    );
    assert!(asked.stderr.contains("PLUGINS NOT READY"));
    assert!(asked.stdout.contains("all done"));
}

#[test]
fn a_late_plugin_can_be_called_in_the_same_ask() {
    late_plugin_is_usable(
        json!({"name": "mcp_plugin", "arguments": {
            "action": "call", "plugin": "late", "tool": "echo", "arguments": {}}}),
        "",
    );
}

#[test]
fn a_late_eager_plugin_can_be_called_by_its_direct_name() {
    late_plugin_is_usable(
        json!({"name": "mcp__late__echo", "arguments": {}}),
        "eager = true",
    );
}

#[test]
fn describe_waits_for_a_late_plugin() {
    let tmp = tempfile::tempdir().unwrap();
    let ready = tmp.path().join("ready");
    add_plugin(tmp.path(), "late", &ready, "");
    let call = json!({"name": "mcp_plugin", "arguments": {"action": "describe", "plugin": "late"}});
    let asked = ask(tmp.path(), &ready, call);
    let second = asked.requests[1]["messages"].to_string();
    assert!(second.contains("mcp__late__echo"), "got: {second}");
}

#[test]
fn a_hung_plugin_neither_holds_up_the_answer_nor_outlives_it() {
    let tmp = tempfile::tempdir().unwrap();
    let ready = tmp.path().join("ready");
    std::fs::write(&ready, "").unwrap();
    add_plugin(tmp.path(), "good", &ready, "");
    add_plugin(tmp.path(), "hung", &tmp.path().join("never"), "");
    let call = json!({"name": "mcp_plugin", "arguments": {
        "action": "call", "plugin": "good", "tool": "echo", "arguments": {}}});
    let started = Instant::now();
    let asked = ask(tmp.path(), &ready, call);
    assert!(
        started.elapsed() < Duration::from_secs(25),
        "waited for the hung plugin"
    );
    assert!(asked.requests[1]["messages"]
        .to_string()
        .contains("pong-from-plugin"));
    assert!(asked.stdout.contains("all done"));
    let pid: i32 = std::fs::read_to_string(tmp.path().join("hung.pid"))
        .unwrap()
        .parse()
        .unwrap();
    // The kill is sent before `ask` ends; give the system a moment to finish it. A killed process
    // that nobody has reaped yet has ended too: its state is `Z`, and in a container whose PID 1
    // does not reap orphans it stays that way.
    let gone = (0..100).any(|_| {
        std::thread::sleep(Duration::from_millis(20));
        let ps = Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output()
            .unwrap();
        let state = String::from_utf8_lossy(&ps.stdout);
        state.trim().is_empty() || state.trim_start().starts_with('Z')
    });
    assert!(gone, "the hung plugin process is still running");
}
