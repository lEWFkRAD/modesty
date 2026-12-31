use std::sync::Arc;

use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    Json,
};
use modesty_core::{MemorySnapshot, ModestyConfig, ModestyRuntime, SessionSummary, ThinkingLevel};
use modesty_effects::{EffectDecision, EffectPolicy};
use modesty_rsi::RsiTrainConfig;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::main_home::MainHome;
use crate::routes::transcript::{chat_page_json, MessagesQuery};
use crate::{
    extract_session_origin, AutoApproveReq, CreateSessionReq, SecretSetReq, SessionCreated,
    SessionQuery,
};

pub(crate) fn read_git_short_rev(repo_dir: &str) -> String {
    let git_dir = std::path::Path::new(repo_dir).join(".git");
    let Ok(head) = std::fs::read_to_string(git_dir.join("HEAD")) else {
        return "dev".to_string();
    };
    let head = head.trim();
    let sha = if let Some(ref_path) = head.strip_prefix("ref: ") {
        std::fs::read_to_string(git_dir.join(ref_path.trim()))
            .ok()
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    } else {
        head.to_string()
    };
    if sha.len() >= 7 {
        sha[..7].to_string()
    } else {
        "dev".to_string()
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct SettingsUpdateReq {
    base_url: Option<String>,
    model: Option<String>,
    thinking_level: Option<String>,
    harness_mode: Option<String>,
    resource_meter_enabled: Option<bool>,
    look_for_updates: Option<bool>,
    tir_mode: Option<String>,
    cwd: Option<String>,
    system_prompt: Option<String>,
    auto_approve: Option<bool>,
    auto_apply_verified_diff: Option<bool>,
    write_file: Option<EffectDecision>,
    exec_command: Option<EffectDecision>,
    plugin_tool: Option<EffectDecision>,
    plugin_tool_read: Option<EffectDecision>,
    send_message: Option<EffectDecision>,
    allowed_workspaces: Option<Vec<String>>,
    deny_command_patterns: Option<Vec<String>>,
    chronoception: Option<modesty_core::ChronoceptionConfig>,
    proprioception: Option<modesty_core::ProprioceptionConfig>,
}

pub(crate) async fn api_get_settings(State(rt): State<Arc<ModestyRuntime>>) -> Json<Value> {
    let mut cfg = rt.config.clone();
    cfg.model = rt.active_model().await;
    cfg.thinking_level = rt.active_thinking_level().await;
    cfg.harness_mode = rt.active_harness_mode().await;
    cfg.system_prompt = rt.live_system_prompt.read().await.clone();
    cfg.policy = rt.effects.policy();
    cfg.auto_approve = rt.effects.is_auto_approve();
    cfg.chronoception = rt.senses.chrono_config();
    cfg.proprioception = rt.senses.proprio_config();
    let cfg_path = cfg.config_file_path();
    let repo_dir = std::env::var("MODESTY_REPO_DIR").unwrap_or_else(|_| {
        std::env::var("HOME")
            .map(|h| format!("{h}/modesty"))
            .unwrap_or_else(|_| ".".to_string())
    });
    let git_rev = read_git_short_rev(&repo_dir);
    Json(json!({
        "config": cfg,
        "default_system_prompt": ModestyConfig::default_system_prompt(),
        "config_path": cfg_path.to_string_lossy(),
        "git_rev": git_rev,
    }))
}

pub(crate) async fn api_save_settings(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<SettingsUpdateReq>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let mut cfg = ModestyConfig::load(Some(&rt.config.config_file_path()))
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
    let mut restart_needed = false;

    if let Some(v) = req
        .base_url
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        if v != rt.config.base_url {
            restart_needed = true;
        }
        cfg.base_url = v;
    }
    if let Some(v) = req
        .model
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        if let Err(err) = rt.basalt.validate_model_route(&v) {
            return Err((StatusCode::BAD_REQUEST, err));
        }
        let typed_url = (cfg.base_url != rt.config.base_url).then(|| cfg.base_url.clone());
        rt.choose_model(&v, &mut cfg).await;
        if let Some(url) = typed_url {
            cfg.base_url = url;
        }
    } else {
        rt.keep_model_in(&mut cfg).await;
    }
    if let Some(raw_level) = req.thinking_level.as_deref() {
        if let Some(level) = ThinkingLevel::parse_str(raw_level) {
            rt.set_thinking_level(level).await;
            cfg.thinking_level = level;
        }
    } else {
        cfg.thinking_level = rt.active_thinking_level().await;
    }
    if let Some(raw_mode) = req.harness_mode.as_deref() {
        if let Some(mode) = modesty_core::HarnessMode::parse_str(raw_mode) {
            rt.set_harness_mode(mode).await;
            cfg.harness_mode = mode;
        }
    } else {
        cfg.harness_mode = rt.active_harness_mode().await;
    }
    if let Some(rm) = req.resource_meter_enabled {
        if rm != rt.config.resource_meter_enabled {
            restart_needed = true;
        }
        cfg.resource_meter_enabled = rm;
    }
    if let Some(look) = req.look_for_updates {
        cfg.look_for_updates = look;
    }
    if let Some(c) = req.chronoception {
        rt.senses.set_chrono_config(c.clone());
        cfg.chronoception = c;
    } else {
        cfg.chronoception = rt.senses.chrono_config();
    }
    if let Some(p) = req.proprioception {
        rt.senses.set_proprio_config(p.clone());
        cfg.proprioception = p;
    } else {
        cfg.proprioception = rt.senses.proprio_config();
    }
    if let Some(v) = req
        .tir_mode
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        if v != rt.config.tir_mode {
            restart_needed = true;
        }
        cfg.tir_mode = v;
    }
    if let Some(v) = req
        .cwd
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        if v != rt.config.cwd {
            restart_needed = true;
        }
        cfg.cwd = v;
    }
    if let Some(sp) = req.system_prompt {
        let trimmed = sp.trim().to_string();
        let next_sp = if trimmed.is_empty() {
            ModestyConfig::default_system_prompt().to_string()
        } else {
            trimmed
        };
        *rt.live_system_prompt.write().await = next_sp.clone();
        cfg.system_prompt = next_sp;
    } else {
        cfg.system_prompt = rt.live_system_prompt.read().await.clone();
    }

    let mut pol: EffectPolicy = rt.effects.policy();
    if let Some(b) = req.auto_apply_verified_diff {
        pol.auto_apply_verified_diff = b;
    }
    if let Some(d) = req.write_file {
        pol.write_file = d;
    }
    if let Some(d) = req.exec_command {
        pol.exec_command = d;
    }
    if let Some(d) = req.plugin_tool {
        pol.plugin_tool = d;
    }
    if let Some(d) = req.plugin_tool_read {
        pol.plugin_tool_read = d;
    }
    if let Some(d) = req.send_message {
        pol.send_message = d;
    }
    if let Some(ws) = req.allowed_workspaces {
        pol.allowed_workspaces = ws;
    }
    if let Some(dp) = req.deny_command_patterns {
        pol.deny_command_patterns = dp;
    }
    // The settings form sends this switch along with the individual settings. It only counts
    // when someone flipped it; otherwise it would undo an "Ask first" chosen in the same form.
    if let Some(enabled) = req.auto_approve {
        if enabled != rt.effects.is_auto_approve() {
            pol.set_auto_approve(enabled);
        }
    }
    rt.effects.set_policy(pol.clone());
    cfg.auto_approve = pol.is_auto_approve();
    cfg.policy = pol;

    let path = rt.config.config_file_path();
    cfg.save_to(&path)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(json!({
        "ok": true,
        "restart_needed": restart_needed,
        "config_path": path.to_string_lossy(),
        "auto_approve": cfg.auto_approve,
    })))
}

pub(crate) async fn api_set_auto_approve(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(body): Json<AutoApproveReq>,
) -> Json<Value> {
    rt.effects.set_auto_approve(body.enabled);
    let mut cfg = match ModestyConfig::load(Some(&rt.config.config_file_path())) {
        Ok(cfg) => cfg,
        Err(e) => {
            return Json(json!({
                "ok": false,
                "error": format!("{e:#}"),
                "auto_approve": rt.effects.is_auto_approve(),
            }))
        }
    };
    cfg.policy.set_auto_approve(body.enabled);
    cfg.auto_approve = cfg.policy.is_auto_approve();
    let _ = cfg.save_to(&rt.config.config_file_path());
    Json(json!({"ok": true, "auto_approve": rt.effects.is_auto_approve()}))
}

/// The chat list as the apps get it: each summary as JSON, the persistent Main chat marked
/// `"main": true`. Without a search the Main chat comes first, also when it is older than the
/// listed page. When Main lives on another computer, that one is Main, and the one from here is a
/// chat like any other. It is marked `"passed_on": true`, so that a phone that knows both
/// computers opens it where it lives. `"last_line"` is the last thing said in it, for the line
/// under its name.
async fn sessions_with_main(
    rt: &ModestyRuntime,
    home: Option<&MainHome>,
    list: Vec<SessionSummary>,
    query: Option<&str>,
) -> Vec<Value> {
    let main = rt.sessions.main_session_summary().await.ok().flatten();
    let main_id = main.as_ref().map(|m| m.id.clone());
    let pin_first = query.is_none();
    let mut out: Vec<Value> = Vec::with_capacity(list.len() + 1);
    if let Some(home) = home {
        let main = match query {
            Some(query) => home.found(query).await,
            None => home.summary().await,
        };
        out.extend(main.map(|mut main| {
            main["passed_on"] = json!(true);
            main
        }));
        for s in list {
            let was_main = main_id.as_deref() == Some(s.id.as_str());
            let mut v = json!(s);
            if was_main && s.title == modesty_core::MAIN_SESSION_TITLE {
                v["title"] = json!("Main, on this computer only");
            }
            out.push(v);
        }
    } else {
        if let Some(main) = main.as_ref().filter(|_| pin_first) {
            let mut v = json!(main);
            v["main"] = json!(true);
            out.push(v);
        }
        for s in list {
            let is_main = main_id.as_deref() == Some(s.id.as_str());
            if is_main && pin_first {
                continue;
            }
            let mut v = json!(s);
            if is_main {
                v["main"] = json!(true);
            }
            out.push(v);
        }
    }
    add_last_lines(rt, &mut out).await;
    out
}

/// Fills in `"last_line"`. A Main from another computer already has its own.
async fn add_last_lines(rt: &ModestyRuntime, chats: &mut [Value]) {
    let ids: Vec<String> = chats
        .iter()
        .filter_map(|chat| chat["id"].as_str().map(str::to_string))
        .collect();
    let said = rt.sessions.last_words(&ids).await.unwrap_or_default();
    for chat in chats {
        let Some(chat) = chat.as_object_mut() else {
            continue;
        };
        let last = chat
            .get("id")
            .and_then(Value::as_str)
            .and_then(|id| said.get(id));
        let line = last.and_then(|(mine, text)| last_line(*mine, text));
        chat.entry("last_line").or_insert(json!(line));
    }
}

/// One plain line of what was said last, without marks and without the notes on attached files.
/// An answer that is data shows the words in it, and Modesty's own note on a turn stays out.
fn last_line(mine: bool, text: &str) -> Option<String> {
    let typed = text.split("[Attached ").next().unwrap_or(text);
    let words = if mine {
        crate::web::strip_markdown_for_tts(typed)
    } else {
        let answer = typed.split("[Modesty: ").next().unwrap_or(typed).trim();
        if is_data(answer) {
            words_in_data(answer).unwrap_or_default()
        } else {
            without_number(&crate::web::strip_markdown_for_tts(answer)).to_string()
        }
    };
    let words = words.split_whitespace().collect::<Vec<_>>().join(" ");
    let short: String = words.chars().take(120).collect();
    match (mine, short.is_empty()) {
        (true, true) => Some("You shared a file".to_string()),
        (true, false) => Some(format!("You: {short}")),
        (false, true) => None,
        (false, false) => Some(short),
    }
}

/// JSON, which jobs write for other programs to read.
fn is_data(text: &str) -> bool {
    let mut chars = text.chars().filter(|c| !c.is_whitespace());
    match (chars.next(), chars.next()) {
        (Some('{'), Some('"' | '}')) => true,
        (Some('['), next) => matches!(next, Some('{' | '"')),
        _ => false,
    }
}

/// The words meant for people in such an answer. Only its start is here, so it may break off.
fn words_in_data(text: &str) -> Option<String> {
    ["summary", "message", "text", "title"]
        .iter()
        .find_map(|key| {
            let (_, after) = text.split_once(&format!("\"{key}\""))?;
            let after = after.trim_start().strip_prefix(':')?.trim_start();
            let mut quoted = String::from('"');
            let mut chars = after.strip_prefix('"')?.chars();
            while let Some(c) = chars.next().filter(|c| *c != '"') {
                if c != '\\' {
                    quoted.push(c);
                } else if let Some(escaped) = chars.next() {
                    quoted.extend([c, escaped]);
                }
            }
            quoted.push('"');
            serde_json::from_str::<String>(&quoted).ok()
        })
        .filter(|words| !words.trim().is_empty())
}

/// Without the "(1)" or "1." of a list that the line would only begin.
fn without_number(line: &str) -> &str {
    let rest = line.strip_prefix('(').unwrap_or(line);
    let after = rest.trim_start_matches(|c: char| c.is_ascii_digit());
    let digits = rest.len() - after.len();
    let end = if rest.len() < line.len() { ") " } else { ". " };
    match after.strip_prefix(end) {
        Some(words) if (1..=2).contains(&digits) => words,
        _ => line,
    }
}

#[cfg(test)]
mod last_line_tests {
    use super::last_line;

    #[test]
    fn data_and_notes_do_not_show() {
        let line = |text: &str| last_line(false, text);
        assert_eq!(
            line(r#"{"summary":"No calendar events. \"Rent\" is due.","items":[]}"#).as_deref(),
            Some("No calendar events. \"Rent\" is due.")
        );
        // Only the start of a long answer is read.
        assert_eq!(
            line(r#"{ "day": 3, "summary": "New mail today includ"#).as_deref(),
            Some("New mail today includ")
        );
        assert_eq!(line(r#"[{"id":7}]"#), None);
        assert_eq!(
            line("Steam is still running.\n\n[Modesty: not verified. This turn changed /x.]")
                .as_deref(),
            Some("Steam is still running.")
        );
        assert_eq!(
            line("(1) Verified\n(2) Cleaned").as_deref(),
            Some("Verified (2) Cleaned")
        );
        assert_eq!(line("1. Milk").as_deref(), Some("Milk"));
        assert_eq!(
            line("2026. A good year").as_deref(),
            Some("2026. A good year")
        );
        assert_eq!(
            line("[x] Paint the door").as_deref(),
            Some("[x] Paint the door")
        );
        assert_eq!(
            last_line(true, r#"{"summary":"mine"}"#).as_deref(),
            Some(r#"You: {"summary":"mine"}"#)
        );
    }

    #[test]
    fn it_reads_like_a_message_not_like_markdown() {
        assert_eq!(
            last_line(false, "## Done\n\n**340** for `6` tiles\n```sh\nls\n```").as_deref(),
            Some("Done 340 for 6 tiles")
        );
        assert_eq!(
            last_line(
                true,
                "What is this? [Attached image #1 (2 KB, saved at /x.jpg)]"
            )
            .as_deref(),
            Some("You: What is this?")
        );
        assert_eq!(
            last_line(true, "[Attached file: a.pdf (1 KB, saved at /a.pdf)]").as_deref(),
            Some("You shared a file")
        );
        assert_eq!(last_line(false, "```\nls\n```"), None);
    }
}

pub(crate) async fn api_sessions(
    State(rt): State<Arc<ModestyRuntime>>,
    State(home): State<Option<Arc<MainHome>>>,
    Query(params): Query<SessionQuery>,
) -> Json<Vec<Value>> {
    if let Some(q) = params.q.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(mut found) = rt.sessions.search(q).await {
            found.retain(|s| !s.archived);
            return Json(sessions_with_main(&rt, home.as_deref(), found, Some(q)).await);
        }
        // Fallback substring filter on titles if FTS syntax rejected special chars
        let low = q.to_lowercase();
        let all = rt.sessions.list_open_sessions().await.unwrap_or_default();
        let found = all
            .into_iter()
            .filter(|s| s.title.to_lowercase().contains(&low) || s.id.to_lowercase().contains(&low))
            .collect();
        return Json(sessions_with_main(&rt, home.as_deref(), found, Some(q)).await);
    }
    let list = rt.sessions.list_open_sessions().await.unwrap_or_default();
    Json(sessions_with_main(&rt, home.as_deref(), list, None).await)
}

/// The persistent Main chat's id, creating the chat on first use. The apps open to it. Another
/// gateway that shows this Main as its own gets everything it needs with this one request.
pub(crate) async fn api_main_session(
    State(rt): State<Arc<ModestyRuntime>>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let (id, created) = rt
        .sessions
        .ensure_main_session()
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let summary = rt
        .sessions
        .main_session_summary()
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let mut session = [json!(summary)];
    add_last_lines(&rt, &mut session).await;
    let [session] = session;
    Ok(Json(json!({
        "id": id,
        "created": created,
        "title": modesty_core::MAIN_SESSION_TITLE,
        "session": session,
        "running": rt.active_session_ids().contains(&id),
    })))
}

#[derive(Deserialize)]
pub(crate) struct MemoryUpdateReq {
    soul: Option<String>,
    memory: Option<String>,
    user: Option<String>,
}

pub(crate) async fn api_get_memory(State(rt): State<Arc<ModestyRuntime>>) -> Json<MemorySnapshot> {
    Json(rt.memory_snapshot().await)
}

pub(crate) async fn api_save_memory(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<MemoryUpdateReq>,
) -> Result<Json<MemorySnapshot>, (StatusCode, String)> {
    if let Some(soul) = req.soul {
        rt.write_memory_file("SOUL.md", &soul)
            .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    }
    if let Some(memory) = req.memory {
        rt.write_memory_file("MEMORY.md", &memory)
            .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    }
    if let Some(user) = req.user {
        rt.write_memory_file("USER.md", &user)
            .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    }
    Ok(Json(rt.memory_snapshot().await))
}

pub(crate) async fn api_plugins(State(rt): State<Arc<ModestyRuntime>>) -> Json<Value> {
    let reg = rt.plugins.lock().await;
    let manifests = reg.list_manifests();
    let tools = reg.list_tools();
    let statuses = reg.plugin_statuses();
    Json(json!({
        "manifests": manifests,
        "tools": tools,
        "statuses": statuses,
    }))
}

pub(crate) async fn api_secrets_list(State(rt): State<Arc<ModestyRuntime>>) -> Json<Value> {
    rt.reload_vault_from_disk().await;
    let handles = rt.vault.read().await.list_handles();
    Json(json!({ "handles": handles }))
}

pub(crate) async fn api_secrets_set(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<SecretSetReq>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let scope = req.scope.trim();
    let name = req.name.trim();
    if scope.is_empty() || name.is_empty() || req.value.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "scope, name, and value are required".into(),
        ));
    }
    rt.vault
        .write()
        .await
        .set(scope, name, &req.value)
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    rt.sync_redactor().await;
    Ok(Json(
        json!({"ok": true, "handle": format!("secret://{scope}/{name}")}),
    ))
}

pub(crate) async fn api_secrets_delete(
    State(rt): State<Arc<ModestyRuntime>>,
    Path((scope, name)): Path<(String, String)>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let removed = rt
        .vault
        .write()
        .await
        .remove(&scope, &name)
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    rt.sync_redactor().await;
    Ok(Json(json!({"ok": true, "removed": removed})))
}

pub(crate) async fn api_rsi_export(
    State(rt): State<Arc<ModestyRuntime>>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let data_dir = ModestyConfig::expand_path(&rt.config.data_dir);
    let out_path = data_dir.join("rsi-export.jsonl");
    let mut redactor = rt
        .redactor
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    redactor.load_host_private_literals(&data_dir);
    let exported = rt
        .rsi
        .export_jsonl(&out_path, 2000, &redactor)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let cfg = RsiTrainConfig::default();
    let cmd_preview = format!(
        "{} {} --dataset {} --out {}",
        cfg.python_bin.display(),
        cfg.script_path.display(),
        out_path.display(),
        cfg.out_dir.display()
    );
    Ok(Json(json!({
        "ok": true,
        "exported_traces": exported,
        "dataset_path": out_path.to_string_lossy(),
        "dry_run_command": cmd_preview,
    })))
}

pub(crate) async fn api_create_session(
    State(rt): State<Arc<ModestyRuntime>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<SessionCreated>, (StatusCode, String)> {
    // Lenient by design: the pre-origin handler ignored the request body
    // entirely, so a non-empty body that does not parse as a
    // CreateSessionReq is treated as an empty create request instead of
    // failing session creation with a 400. Only a body that parses
    // contributes its origin field.
    let body_origin = if body.iter().all(|b| b.is_ascii_whitespace()) {
        None
    } else {
        serde_json::from_slice::<CreateSessionReq>(&body)
            .ok()
            .and_then(|req| req.origin)
    };
    let origin = extract_session_origin(body_origin.as_deref(), &headers);
    let id = rt.create_session_with_origin(origin.as_deref()).await;
    Ok(Json(SessionCreated { id, origin }))
}

#[derive(Deserialize)]
pub(crate) struct RenameSessionReq {
    title: String,
}

pub(crate) async fn api_rename_session(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Json(req): Json<RenameSessionReq>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let ok = rt
        .sessions
        .rename_session(&id, &req.title)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if !ok {
        return Err((
            StatusCode::NOT_FOUND,
            "session not found or empty title".into(),
        ));
    }
    Ok(Json(
        json!({ "ok": true, "id": id, "title": req.title.trim() }),
    ))
}

/// The chats the owner put away, the newest first. An app takes a 404 or 405 here to mean that this
/// Modesty can neither archive nor branch.
pub(crate) async fn api_archived_sessions(
    State(rt): State<Arc<ModestyRuntime>>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let list = rt
        .sessions
        .list_archived_sessions()
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let mut rows: Vec<Value> = list.iter().map(|s| json!(s)).collect();
    add_last_lines(&rt, &mut rows).await;
    Ok(Json(json!({ "sessions": rows })))
}

#[derive(Deserialize)]
pub(crate) struct ArchiveSessionReq {
    /// False brings the chat back.
    archived: bool,
}

pub(crate) async fn api_archive_session(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Json(req): Json<ArchiveSessionReq>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let done = rt
        .sessions
        .set_session_archived(&id, req.archived)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if !done {
        return Err((
            StatusCode::NOT_FOUND,
            "there is no such chat, or it is Main".into(),
        ));
    }
    Ok(Json(
        json!({ "ok": true, "id": id, "archived": req.archived }),
    ))
}

/// A new chat with everything said in this one so far.
pub(crate) async fn api_branch_session(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    // Half an answer would leave the copy with questions to tools that nobody answers.
    if rt.active_session_ids().contains(&id) {
        return Err((
            StatusCode::CONFLICT,
            "Modesty is still answering in this chat".into(),
        ));
    }
    let made = rt
        .sessions
        .branch_session(&id)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let Some((new, title)) = made else {
        return Err((StatusCode::NOT_FOUND, "session not found".into()));
    };
    Ok(Json(json!({ "ok": true, "id": new, "title": title })))
}

pub(crate) async fn api_delete_session(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let deleted = rt
        .delete_session(&id)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({ "ok": true, "deleted": deleted })))
}

/// The full transcript, exactly as it always was, or with `?view=chat` only what a chat
/// screen draws: see [`crate::routes::transcript`].
pub(crate) async fn api_messages(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Query(query): Query<MessagesQuery>,
) -> Result<axum::response::Response, (StatusCode, String)> {
    let chat_view = match query.view.as_deref() {
        None => false,
        Some("chat") => true,
        Some(_) => return Err((StatusCode::BAD_REQUEST, "unknown view".to_string())),
    };
    // History lives in the local store, not the engine, so a failure here is
    // a real store/lookup problem — surface it instead of masking it as an
    // empty session (the old `unwrap_or_default()` hid every failure).
    let exists = match rt.sessions.session_exists(&id).await {
        Ok(exists) => exists,
        Err(e) => {
            tracing::warn!(
                method = "GET",
                path = "/api/sessions/{id}/messages",
                session_id = %id,
                status = 500,
                error = %e,
                "messages load failed"
            );
            return Err((StatusCode::INTERNAL_SERVER_ERROR, e.to_string()));
        }
    };
    if !exists {
        tracing::warn!(
            method = "GET",
            path = "/api/sessions/{id}/messages",
            session_id = %id,
            status = 404,
            error = "session not found",
            "messages load failed"
        );
        return Err((StatusCode::NOT_FOUND, "session not found".to_string()));
    }
    let loaded = if chat_view {
        match rt.sessions.chat_page(&id, query.chat_page_request()).await {
            Ok(Some(page)) => Ok(Json(chat_page_json(&id, page)).into_response()),
            // Deleted since the check above.
            Ok(None) => return Err((StatusCode::NOT_FOUND, "session not found".to_string())),
            Err(e) => Err(e),
        }
    } else {
        let messages = rt.sessions.get_messages(&id).await;
        messages.map(|messages| Json(messages).into_response())
    };
    match loaded {
        Ok(reply) => Ok(reply),
        Err(e) => {
            tracing::warn!(
                method = "GET",
                path = "/api/sessions/{id}/messages",
                session_id = %id,
                status = 500,
                error = %e,
                "messages load failed"
            );
            Err((StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn deleting_a_chat_stops_its_turn_and_its_subagents_only() {
        let dir = tempfile::tempdir().unwrap();
        // The model accepts a connection and never answers, so turns and subagents keep running.
        let model = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let config = modesty_core::ModestyConfig {
            data_dir: dir.path().to_string_lossy().to_string(),
            cwd: dir.path().to_string_lossy().to_string(),
            base_url: format!("http://{}/v1", model.local_addr().unwrap()),
            model: "a-model".to_string(),
            // Nothing may reach the memory service of the machine that runs the tests.
            hindsight_url: "http://127.0.0.1:9".to_string(),
            hindsight_auto_retain: false,
            ..Default::default()
        };
        tokio::spawn(async move {
            let mut open = Vec::new();
            while let Ok((stream, _)) = model.accept().await {
                open.push(stream);
            }
        });
        let vault = modesty_secrets::SecretVault::in_memory();
        let rt = ModestyRuntime::init(config, vault).unwrap();
        let mut chats = Vec::new();
        for title in ["deleted", "kept"] {
            let chat = rt.sessions.create_session(title).await.unwrap();
            let req = modesty_core::SubagentSpawnRequest {
                parent_session_id: chat.clone(),
                role: "research".to_string(),
                persona: String::new(),
                prompt: "look around".to_string(),
                context: None,
                read_only: None,
                max_steps: 5,
                execution_timeout_secs: 120,
                model: None,
                thinking_level: None,
                allowed_tools: None,
                cwd: None,
            };
            let id = rt.spawn_subagent_direct(req, None).await.unwrap().id;
            let (turn, chat_id) = (Arc::clone(&rt), chat.clone());
            let (tx, _) = tokio::sync::mpsc::unbounded_channel();
            tokio::spawn(async move { turn.run_turn(&chat_id, "hello", tx).await });
            chats.push((chat, id));
        }
        while rt.active_session_ids().len() < 2 {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }

        let (deleted, kept) = (&chats[0], &chats[1]);
        let reply = api_delete_session(State(Arc::clone(&rt)), Path(deleted.0.clone()))
            .await
            .unwrap();
        assert_eq!(reply.0["deleted"], true);
        let list = rt.subagents.list().await;
        let listed: Vec<_> = list.iter().map(|i| (&i.id, i.status.as_str())).collect();
        assert_eq!(listed, [(&kept.1, "running")]);
        assert_eq!(rt.subagents.active_count().await, 1);
        assert_eq!(rt.active_session_ids(), std::slice::from_ref(&kept.0));
        assert!(!rt.sessions.session_exists(&deleted.0).await.unwrap());
    }
}
