use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use modesty_core::{ModestyRuntime, StreamEvent};
use serde_json::{json, Value};
use tracing::info;

use super::{discord_user_allowed, DISCORD_NEEDS_ALLOWED_USERS};

/// Discord Bot REST channel poller (zero extra WS crates, supports `!approve`, `!deny`, `!good`, `!bad`, `!rsi`, `!new`).
pub async fn run_discord_gateway(
    runtime: Arc<ModestyRuntime>,
    bot_token: String,
    channel_ids: Vec<String>,
    allowed_user_ids: Vec<String>,
) -> Result<()> {
    // Discord turns run with the owner's tools, so never start open to a whole channel.
    if allowed_user_ids.is_empty() {
        anyhow::bail!(DISCORD_NEEDS_ALLOWED_USERS);
    }
    let client = crate::build_http_client(
        Some(Duration::from_secs(10)),
        Some(Duration::from_secs(30)),
        false,
    );
    let auth = format!("Bot {bot_token}");

    // Fetch our own bot user ID so we never reply to ourselves.
    let self_id = client
        .get("https://discord.com/api/v10/users/@me")
        .header("Authorization", &auth)
        .send()
        .await
        .ok()
        .map(|r| async move { r.json::<Value>().await.ok() });
    let bot_user_id: String = match self_id {
        Some(fut) => fut
            .await
            .and_then(|v| v["id"].as_str().map(|s| s.to_string()))
            .unwrap_or_default(),
        None => String::new(),
    };

    // Resolve the bot's own role IDs in each guild represented by `channel_ids`
    // so tagging the bot's managed role (e.g. `@Modesty` role) counts as tagging the bot.
    let mut bot_role_ids: Vec<String> = Vec::new();
    if !bot_user_id.is_empty() {
        let mut seen_guilds: std::collections::HashSet<String> = std::collections::HashSet::new();
        for ch in &channel_ids {
            let Ok(ch_resp) = client
                .get(format!("https://discord.com/api/v10/channels/{ch}"))
                .header("Authorization", &auth)
                .send()
                .await
            else {
                continue;
            };
            let Ok(ch_json) = ch_resp.json::<Value>().await else {
                continue;
            };
            let Some(guild_id) = ch_json["guild_id"].as_str() else {
                continue;
            };
            if !seen_guilds.insert(guild_id.to_string()) {
                continue;
            }
            if let Ok(mem_resp) = client
                .get(format!(
                    "https://discord.com/api/v10/guilds/{guild_id}/members/{bot_user_id}"
                ))
                .header("Authorization", &auth)
                .send()
                .await
            {
                if let Ok(mem) = mem_resp.json::<Value>().await {
                    if let Some(roles) = mem["roles"].as_array() {
                        for r in roles.iter().filter_map(|v| v.as_str()) {
                            if !bot_role_ids.iter().any(|existing| existing == r) {
                                bot_role_ids.push(r.to_string());
                            }
                        }
                    }
                }
            }
        }
    }

    let mut last_msg_ids: HashMap<String, String> = HashMap::new();
    let mut channel_sessions: HashMap<String, String> = HashMap::new();

    // Seed each channel with its latest message ID so we don't replay history on startup.
    for ch in &channel_ids {
        let url = format!("https://discord.com/api/v10/channels/{ch}/messages?limit=1");
        if let Ok(resp) = client.get(&url).header("Authorization", &auth).send().await {
            if let Ok(arr) = resp.json::<Vec<Value>>().await {
                if let Some(id) = arr.first().and_then(|m| m["id"].as_str()) {
                    last_msg_ids.insert(ch.clone(), id.to_string());
                }
            }
        }
    }

    info!("Discord gateway started ({} channel(s))", channel_ids.len());

    loop {
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        for ch in &channel_ids {
            let url = match last_msg_ids.get(ch) {
                Some(after) => format!(
                    "https://discord.com/api/v10/channels/{ch}/messages?after={after}&limit=10"
                ),
                None => format!("https://discord.com/api/v10/channels/{ch}/messages?limit=5"),
            };
            let resp = match client.get(&url).header("Authorization", &auth).send().await {
                Ok(r) if r.status().is_success() => r,
                _ => continue,
            };
            let mut msgs: Vec<Value> = match resp.json().await {
                Ok(v) => v,
                Err(_) => continue,
            };
            msgs.reverse(); // oldest first

            for m in msgs {
                let mid = m["id"].as_str().unwrap_or("").to_string();
                if !mid.is_empty() {
                    last_msg_ids.insert(ch.clone(), mid);
                }
                let author_id = m["author"]["id"].as_str().unwrap_or("");
                let is_bot = m["author"]["bot"].as_bool().unwrap_or(false);
                if is_bot || (!bot_user_id.is_empty() && author_id == bot_user_id) {
                    continue;
                }
                if !discord_user_allowed(&allowed_user_ids, author_id) {
                    continue;
                }
                let content = m["content"].as_str().unwrap_or("").trim().to_string();
                let is_command = content.starts_with("!approve ")
                    || content.starts_with("!deny ")
                    || matches!(content.as_str(), "!new" | "!good" | "!bad" | "!rsi");

                // Only reply in guild channels when explicitly tagged (user mention,
                // bot role mention, or direct reply to one of our messages), plus
                // explicit `!` gateway commands.
                if !is_command && !discord_message_tags_bot(&m, &bot_user_id, &bot_role_ids) {
                    continue;
                }

                let cleaned = strip_discord_bot_mentions(&content, &bot_user_id, &bot_role_ids);
                let author_name = m["author"]["global_name"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| m["author"]["username"].as_str())
                    .unwrap_or("user");
                let prompt = if is_command {
                    content.clone()
                } else if cleaned.is_empty() {
                    format!("[Discord from {author_name}]: (tagged you with no extra text)")
                } else {
                    format!("[Discord from {author_name}]: {cleaned}")
                };

                let reply =
                    handle_discord_message(&runtime, ch, &prompt, &mut channel_sessions).await;
                let clipped: String = reply.chars().take(1950).collect();
                let _ = client
                    .post(format!(
                        "https://discord.com/api/v10/channels/{ch}/messages"
                    ))
                    .header("Authorization", &auth)
                    .json(&json!({"content": clipped}))
                    .send()
                    .await;
            }
        }
    }
}

pub(crate) fn discord_message_tags_bot(
    msg: &Value,
    bot_user_id: &str,
    bot_role_ids: &[String],
) -> bool {
    if !bot_user_id.is_empty() {
        let user_mentioned = msg["mentions"]
            .as_array()
            .map(|arr| arr.iter().any(|u| u["id"].as_str() == Some(bot_user_id)))
            .unwrap_or(false);
        if user_mentioned {
            return true;
        }
        let content = msg["content"].as_str().unwrap_or("");
        if content.contains(&format!("<@{bot_user_id}>"))
            || content.contains(&format!("<@!{bot_user_id}>"))
        {
            return true;
        }
        if msg["referenced_message"]["author"]["id"].as_str() == Some(bot_user_id) {
            return true;
        }
    }
    if !bot_role_ids.is_empty() {
        let role_mentioned = msg["mention_roles"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str())
                    .any(|rid| bot_role_ids.iter().any(|b| b == rid))
            })
            .unwrap_or(false);
        if role_mentioned {
            return true;
        }
        let content = msg["content"].as_str().unwrap_or("");
        if bot_role_ids
            .iter()
            .any(|rid| content.contains(&format!("<@&{rid}>")))
        {
            return true;
        }
    }
    false
}

pub(crate) fn strip_discord_bot_mentions(
    text: &str,
    bot_user_id: &str,
    bot_role_ids: &[String],
) -> String {
    let mut out = text.to_string();
    if !bot_user_id.is_empty() {
        out = out.replace(&format!("<@{bot_user_id}>"), "");
        out = out.replace(&format!("<@!{bot_user_id}>"), "");
    }
    for rid in bot_role_ids {
        out = out.replace(&format!("<@&{rid}>"), "");
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(crate) async fn handle_discord_message(
    runtime: &Arc<ModestyRuntime>,
    channel_id: &str,
    text: &str,
    sessions: &mut HashMap<String, String>,
) -> String {
    if let Some(id) = text.strip_prefix("!approve ").map(str::trim) {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        return match runtime.decide_approval(id, true, tx).await {
            Ok(out) => format!("✅ Approved: {}", out.output),
            Err(e) => format!("⚠️ Approve failed: {}", runtime.scrub(&e.to_string())),
        };
    }
    if let Some(id) = text.strip_prefix("!deny ").map(str::trim) {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        return match runtime.decide_approval(id, false, tx).await {
            Ok(_) => "❌ Denied.".to_string(),
            Err(e) => format!("⚠️ Deny failed: {}", runtime.scrub(&e.to_string())),
        };
    }
    if text == "!new" {
        let sid = runtime.create_session().await;
        sessions.insert(channel_id.to_string(), sid.clone());
        return format!("🆕 New Modesty session: `{}`", &sid[..sid.len().min(8)]);
    }
    if text == "!good" || text == "!bad" {
        let fb = if text == "!good" { "good" } else { "bad" };
        return if let Some(sid) = sessions.get(channel_id) {
            let _ = runtime.rsi.set_latest_feedback(sid, fb);
            format!("Recorded RSI feedback: **{fb}**.")
        } else {
            "No active session yet.".to_string()
        };
    }
    if text == "!rsi" {
        let sc = runtime.rsi.scorecard(500).unwrap_or_default();
        return format!("```text\n{}\n```", modesty_rsi::format_scorecard(&sc));
    }

    let sid = match sessions.get(channel_id).cloned() {
        Some(id) => id,
        None => {
            let id = runtime.create_session().await;
            sessions.insert(channel_id.to_string(), id.clone());
            id
        }
    };
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    match runtime.run_turn(&sid, text, tx).await {
        Ok(trace) => {
            let mut reply = String::new();
            while let Ok(ev) = rx.try_recv() {
                if let StreamEvent::ContentDelta { text } = ev {
                    reply.push_str(&text);
                }
            }
            let pending = runtime.effects.list_pending();
            if let Some(ap) = pending.iter().find(|p| p.session_id == sid) {
                format!(
                    "{reply}\n\n> **Approval required ({:?})**: {}\n> Reply `!approve {}` or `!deny {}`",
                    ap.risk, ap.summary, ap.id, ap.id
                )
            } else {
                format!(
                    "{reply}\n-# TIR: {} hops · {} rollbacks · {:.1} tok/s",
                    trace.tir_hops.len(),
                    trace.kv_rollbacks,
                    trace.decode_tok_s
                )
            }
        }
        Err(e) => format!("⚠️ Error: {e}"),
    }
}
