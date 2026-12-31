//! The plugin protocol over standard input and output: one JSON message on each line.

use crate::session::Session;
use crate::tools::{call, tool_specs, Answer};
use anyhow::{anyhow, Result};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// The gateway gives up on a call after 30 seconds and then ends the plugin.
const CALL_WITHIN: Duration = Duration::from_secs(27);

/// Runs until the gateway hangs up. `data_dir` is Modesty's own folder.
pub async fn serve_stdio(data_dir: PathBuf) -> Result<()> {
    let mut browser = Session::new(data_dir.join("browser-window"));
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut out = tokio::io::stdout();
    while let Some(line) = lines.next_line().await? {
        let Ok(msg) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        // A message without a number wants no answer.
        let Some(id) = msg.get("id").filter(|id| !id.is_null()) else {
            continue;
        };
        let mut reply = answer(&mut browser, &msg).await;
        reply["jsonrpc"] = json!("2.0");
        reply["id"] = id.clone();
        out.write_all(format!("{reply}\n").as_bytes()).await?;
        out.flush().await?;
    }
    browser.close().await;
    Ok(())
}

async fn answer(browser: &mut Session, msg: &Value) -> Value {
    let params = &msg["params"];
    match msg["method"].as_str().unwrap_or("") {
        "initialize" => json!({"result": {
            "protocolVersion": params["protocolVersion"].as_str().unwrap_or("2024-11-05"),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "modesty-browser", "version": env!("CARGO_PKG_VERSION")},
        }}),
        "ping" => json!({"result": {}}),
        "tools/list" => json!({"result": {"tools": tool_specs()}}),
        "tools/call" => {
            let name = params["name"].as_str().unwrap_or("");
            let done = tokio::time::timeout(CALL_WITHIN, call(browser, name, &params["arguments"]))
                .await
                .unwrap_or_else(|_| {
                    Err(anyhow!(
                        "that took too long. The page may still be loading: use browser_snapshot."
                    ))
                });
            json!({"result": match done {
                Ok(Answer::Text(t)) => json!({"content": [{"type": "text", "text": t}]}),
                Ok(Answer::Picture { png, about }) => json!({"content": [
                    {"type": "text", "text": about},
                    {"type": "image", "data": png, "mimeType": "image/png"},
                ]}),
                Err(e) => json!({"isError": true, "content": [{"type": "text", "text": format!("{e:#}")}]}),
            }})
        }
        other => json!({"error": {"code": -32601, "message": format!("unknown method {other}")}}),
    }
}
