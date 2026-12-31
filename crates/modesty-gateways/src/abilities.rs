//! "What Modesty may do": the switches for the web, the browser and memory, in setup and in
//! Settings. Each says whether it works right now, so that nobody is told "ready" on trust.

use crate::connectors::{manifest_file_path_for, write_manifest_atomic};
use axum::extract::State;
use axum::http::StatusCode;
use axum::Json;
use modesty_browser::{find_browser, PLUGIN_NAME, SUBCOMMAND};
use modesty_core::{ModestyConfig, ModestyRuntime};
use modesty_effects::{try_search, try_search_key, EffectDecision, SearchKeyProblem};
use modesty_plugins::{PluginManifest, THIS_PROGRAM};
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;

type Refused = (StatusCode, String);

fn failed(e: impl std::fmt::Display) -> Refused {
    (StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"))
}

#[derive(Deserialize)]
pub(crate) struct Switch {
    on: bool,
}

pub(crate) async fn api_abilities(State(rt): State<Arc<ModestyRuntime>>) -> Json<Value> {
    let plugin = {
        let reg = rt.plugins.lock().await;
        reg.plugin_statuses()
            .into_iter()
            .find(|p| p.manifest.name == PLUGIN_NAME)
    };
    let found = find_browser();
    let own = plugin
        .as_ref()
        .is_some_and(|p| p.manifest.command != THIS_PROGRAM);
    let memory = rt.memory_snapshot().await;
    Json(json!({
        "web": {
            "on": rt.effects.web_enabled(),
            "sources": rt.effects.search_keys().sources(),
        },
        "browser": {
            "on": plugin.as_ref().is_some_and(|p| p.manifest.enabled),
            "working": plugin.as_ref().is_some_and(|p| p.connected),
            "problem": plugin.as_ref().and_then(|p| p.last_error.clone()).filter(|e| e != "disabled"),
            // Somebody set up a browser plugin of their own: it stays theirs.
            "own_plugin": own,
            "name": found.as_ref().map(|b| b.name),
            "asks": rt.effects.policy().plugin_tool == EffectDecision::Confirm,
        },
        "memory": {
            "notes": count_notes(&memory.memory) + count_notes(&memory.user),
            "room": modesty_core::MEMORY_FILE_LIMIT.saturating_sub(memory.memory.len()),
            "always_read": modesty_core::MEMORY_ALWAYS_READ,
            "used": memory.memory.len(),
            "hermes": hermes_notes(&rt.data_dir_path()).is_some(),
        },
    }))
}

/// Lines that say something: not the empty ones and not the headings.
fn count_notes(text: &str) -> usize {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .count()
}

pub(crate) async fn api_abilities_web(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<Switch>,
) -> Result<Json<Value>, Refused> {
    let path = rt.config.config_file_path();
    let mut cfg = ModestyConfig::load(Some(&path)).map_err(failed)?;
    cfg.web_enabled = req.on;
    cfg.save_to(&path).map_err(failed)?;
    // A company file can keep it off, whatever is chosen here.
    let on = ModestyConfig::load(Some(&path))
        .map_err(failed)?
        .web_enabled;
    rt.effects.set_web_enabled(on);
    Ok(Json(json!({"ok": on == req.on, "on": on})))
}

/// One real search, with whatever is set up now.
pub(crate) async fn api_abilities_web_try(State(rt): State<Arc<ModestyRuntime>>) -> Json<Value> {
    let keys = rt.effects.search_keys();
    Json(match try_search(&keys).await {
        Ok(by) => json!({"ok": true, "by": by}),
        Err(said) => json!({
            "ok": false,
            "needs_key": keys.sources().is_empty(),
            "said": rt.scrub(&said.join("; ")),
        }),
    })
}

#[derive(Deserialize)]
pub(crate) struct SearchKeyReq {
    service: String,
    key: String,
}

/// Takes a key only when a search with it works.
pub(crate) async fn api_abilities_web_key(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<SearchKeyReq>,
) -> Result<Json<Value>, Refused> {
    let (service, key) = (req.service.trim(), req.key.trim());
    if key.is_empty() || key.len() > 400 || key.chars().any(char::is_whitespace) {
        return Err((StatusCode::BAD_REQUEST, "That is not a key.".into()));
    }
    if let Err(problem) = try_search_key(service, key).await {
        let (code, why) = match problem {
            SearchKeyProblem::UnknownService => (StatusCode::BAD_REQUEST, "unknown_service"),
            SearchKeyProblem::Refused => (StatusCode::OK, "refused"),
            SearchKeyProblem::UsedUp => (StatusCode::OK, "used_up"),
            SearchKeyProblem::Unreachable => (StatusCode::OK, "unreachable"),
        };
        if code != StatusCode::OK {
            return Err((code, why.into()));
        }
        return Ok(Json(json!({"ok": false, "why": why})));
    }
    rt.vault
        .write()
        .await
        .set("search", service, key)
        .map_err(failed)?;
    rt.sync_redactor().await;
    Ok(Json(
        json!({"ok": true, "sources": rt.effects.search_keys().sources()}),
    ))
}

fn browser_manifest() -> PluginManifest {
    PluginManifest {
        name: PLUGIN_NAME.into(),
        command: THIS_PROGRAM.into(),
        args: vec![SUBCOMMAND.into()],
        description: "Opens web pages in a browser window of its own, which the user can watch, \
                      and reads, clicks and types there. For pages that need more than reading: \
                      forms, shops, bookings, and sites where the user signs in."
            .into(),
        enabled: true,
        ..Default::default()
    }
}

pub(crate) async fn api_abilities_browser(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<Switch>,
) -> Result<Json<Value>, Refused> {
    let known = {
        let reg = rt.plugins.lock().await;
        reg.list_manifests()
            .into_iter()
            .find(|m| m.name == PLUGIN_NAME)
    };
    // Ours is written anew, so that a newer version also brings its newer description.
    let mut manifest = known
        .filter(|m| m.command != THIS_PROGRAM)
        .unwrap_or_else(browser_manifest);
    if req.on && manifest.command == THIS_PROGRAM && find_browser().is_none() {
        return Ok(Json(json!({"ok": false, "on": false, "why": "no_browser"})));
    }
    manifest.enabled = req.on;
    let dir = rt.plugins_dir();
    write_manifest_atomic(&manifest_file_path_for(&dir, PLUGIN_NAME), &manifest).map_err(failed)?;
    let started = rt
        .upsert_and_connect_plugin(manifest.in_data_dir_of(&dir))
        .await;
    Ok(Json(match started {
        Ok(_) => json!({"ok": true, "on": req.on}),
        Err(e) => json!({"ok": false, "on": req.on, "why": rt.scrub(&e)}),
    }))
}

/// Where Hermes may have its folder on this computer, by its own rules.
fn hermes_homes() -> Vec<PathBuf> {
    let set = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
    if let Some(home) = set("HERMES_HOME") {
        return vec![home.into()];
    }
    let windows = set("LOCALAPPDATA")
        .filter(|_| cfg!(windows))
        .map(|p| PathBuf::from(p).join("hermes"));
    let home = dirs::home_dir().map(|h| h.join(".hermes"));
    windows.into_iter().chain(home).collect()
}

/// What Hermes remembers, or None. Several Modestys can run in one account for different people,
/// and the Hermes there belongs to the account: only the account's own Modesty looks at it.
fn hermes_notes(data_dir: &Path) -> Option<String> {
    let same = |a: &Path, b: &Path| {
        a.canonicalize()
            .ok()
            .zip(b.canonicalize().ok())
            .is_some_and(|(a, b)| a == b)
    };
    if !same(data_dir, &modesty_core::account_modesty_data_dir()) {
        return None;
    }
    hermes_homes().iter().find_map(|h| read_hermes(h))
}

/// Its two files of notes. Entries are kept apart by a line with "§".
fn read_hermes(home: &Path) -> Option<String> {
    const LARGEST: u64 = 256 * 1024;
    let files: Vec<String> = ["USER.md", "MEMORY.md"]
        .iter()
        .map(|name| home.join("memories").join(name))
        .filter(|p| {
            p.metadata()
                .is_ok_and(|m| m.is_file() && m.len() <= LARGEST)
        })
        .filter_map(|p| std::fs::read(p).ok())
        .map(|b| String::from_utf8_lossy(&b).trim().to_string())
        .filter(|text| !text.is_empty())
        .collect();
    (!files.is_empty()).then(|| files.join("\n§\n"))
}

/// Hermes' notes for the import. Nothing is saved here, and nothing is changed at Hermes.
pub(crate) async fn api_memory_import_hermes(
    State(rt): State<Arc<ModestyRuntime>>,
) -> Result<Json<Value>, Refused> {
    let text = hermes_notes(&rt.data_dir_path()).ok_or((
        StatusCode::NOT_FOUND,
        "Hermes has no notes on this computer.".to_string(),
    ))?;
    Ok(Json(json!({"text": rt.scrub(&text)})))
}

#[derive(Deserialize)]
pub(crate) struct ImportReq {
    /// Where the lines come from, as the heading says it: "ChatGPT", "Claude".
    from: String,
    items: Vec<String>,
}

/// Adds the lines the user ticked to Modesty's notes.
pub(crate) async fn api_memory_import(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<ImportReq>,
) -> Result<Json<Value>, Refused> {
    let done = rt
        .import_memories(&req.from, &req.items)
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(json!({
        "ok": true,
        "added": done.added,
        "known": done.known,
        "always_read": done.always_read,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client_conn::ClientConn;

    struct Gateway {
        base: String,
        rt: Arc<ModestyRuntime>,
        _dir: tempfile::TempDir,
        client: reqwest::Client,
    }

    async fn gateway() -> Gateway {
        let dir = tempfile::tempdir().unwrap();
        let cfg = ModestyConfig {
            data_dir: dir.path().to_string_lossy().to_string(),
            ..Default::default()
        };
        let vault = modesty_secrets::SecretVault::open_or_create_auto(dir.path(), None).unwrap();
        let rt = ModestyRuntime::init(cfg, vault).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = crate::build_router(rt.clone());
        tokio::spawn(async move {
            let app = app.into_make_service_with_connect_info::<ClientConn>();
            let _ = axum::serve(listener, app).await;
        });
        Gateway {
            base,
            rt,
            _dir: dir,
            client: crate::build_http_client(None, None, true),
        }
    }

    impl Gateway {
        async fn post(&self, path: &str, body: Value) -> (u16, String) {
            let r = self
                .client
                .post(format!("{}{path}", self.base))
                .json(&body)
                .send()
                .await
                .unwrap();
            (r.status().as_u16(), r.text().await.unwrap())
        }

        async fn state(&self) -> Value {
            let url = format!("{}/api/abilities", self.base);
            self.client
                .get(url)
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap()
        }
    }

    #[tokio::test]
    async fn the_web_switch_holds_at_once_and_after_a_restart() {
        let g = gateway().await;
        assert_eq!(g.state().await["web"]["on"], true);
        let has_search =
            |specs: Vec<Value>| specs.iter().any(|s| s["function"]["name"] == "web_search");
        assert!(has_search(g.rt.all_tool_specs().await));

        let (code, said) = g.post("/api/abilities/web", json!({"on": false})).await;
        assert_eq!((code, said.contains("\"on\":false")), (200, true), "{said}");
        assert_eq!(g.state().await["web"]["on"], false);
        assert!(!has_search(g.rt.all_tool_specs().await));
        let said = g.rt.effects.web_search_ex("anything", 3, None, None).await;
        assert!(said.unwrap_err().to_string().contains("turned the web off"));

        let saved = ModestyConfig::load(Some(&g.rt.config.config_file_path())).unwrap();
        assert!(!saved.web_enabled);
    }

    #[tokio::test]
    async fn what_is_no_key_is_never_sent_or_stored() {
        let g = gateway().await;
        for (service, key) in [("tavily", ""), ("tavily", "two words"), ("nobody", "abc")] {
            let (code, _) = g
                .post(
                    "/api/abilities/web/key",
                    json!({"service": service, "key": key}),
                )
                .await;
            assert_eq!(code, 400, "{service} {key:?}");
        }
        assert_eq!(g.state().await["web"]["sources"], json!([]));
    }

    #[tokio::test]
    async fn lines_from_another_assistant_are_added_once_and_the_old_file_is_kept() {
        let g = gateway().await;
        g.rt.write_memory_file("MEMORY.md", "# Notes\n- Likes tea\n")
            .unwrap();
        let body = json!({"from": "ChatGPT", "items": ["- Likes  tea", "Has a dog\nnamed Rex", "", "Has a dog named Rex"]});
        let (code, said) = g.post("/api/memory/import", body.clone()).await;
        assert_eq!(code, 200, "{said}");
        let v: Value = serde_json::from_str(&said).unwrap();
        assert_eq!((&v["added"], &v["known"]), (&json!(1), &json!(2)), "{said}");
        let now = g.rt.memory_snapshot().await.memory;
        assert!(now.starts_with("# Notes\n- Likes tea\n"), "{now}");
        assert!(
            now.contains("## From ChatGPT, brought over on ")
                && now.ends_with("- Has a dog named Rex\n"),
            "{now}"
        );
        assert_eq!(now.matches("Rex").count(), 1);

        let kept = std::fs::read_dir(g._dir.path().join("backups"))
            .unwrap()
            .flatten()
            .find(|e| e.file_name().to_string_lossy().starts_with("MEMORY.md."))
            .expect("the old notes must be kept");
        assert_eq!(
            std::fs::read_to_string(kept.path()).unwrap(),
            "# Notes\n- Likes tea\n"
        );

        // The same again adds nothing and writes nothing.
        let (_, said) = g.post("/api/memory/import", body).await;
        assert!(said.contains("\"added\":0"), "{said}");
        assert_eq!(g.rt.memory_snapshot().await.memory, now);
        assert_eq!(g.state().await["memory"]["notes"], 2);

        // Too much is refused as a whole, with nothing half done.
        let big: Vec<String> = (0..200)
            .map(|i| format!("{i} {}", "x".repeat(400)))
            .collect();
        let (code, said) = g
            .post(
                "/api/memory/import",
                json!({"from": "Claude", "items": big}),
            )
            .await;
        assert_eq!(code, 400);
        assert!(said.contains("too much"), "{said}");
        assert_eq!(g.rt.memory_snapshot().await.memory, now);
    }

    #[tokio::test]
    async fn hermes_notes_are_read_whole_and_never_shown_to_another_persons_modesty() {
        let home = tempfile::tempdir().unwrap();
        assert_eq!(read_hermes(home.path()), None);
        let notes = home.path().join("memories");
        std::fs::create_dir(&notes).unwrap();
        std::fs::write(notes.join("MEMORY.md"), "Uses Linux\n§\nLikes tea\n").unwrap();
        std::fs::write(notes.join("USER.md"), "\n").unwrap();
        assert_eq!(
            read_hermes(home.path()).unwrap(),
            "Uses Linux\n§\nLikes tea"
        );
        std::fs::write(notes.join("USER.md"), "Name is Sam").unwrap();
        assert_eq!(
            read_hermes(home.path()).unwrap(),
            "Name is Sam\n§\nUses Linux\n§\nLikes tea"
        );

        // This gateway has a data folder of its own, so the account's Hermes is none of its business.
        let g = gateway().await;
        assert_eq!(g.state().await["memory"]["hermes"], false);
        let url = format!("{}/api/memory/import/hermes", g.base);
        assert_eq!(g.client.get(url).send().await.unwrap().status(), 404);
    }

    #[tokio::test]
    async fn a_browser_plugin_somebody_set_up_stays_theirs() {
        let g = gateway().await;
        let theirs = PluginManifest {
            name: PLUGIN_NAME.into(),
            command: "/does/not/exist".into(),
            args: vec!["mine.py".into()],
            enabled: false,
            ..Default::default()
        };
        let _ = g.rt.upsert_and_connect_plugin(theirs).await;
        assert_eq!(g.state().await["browser"]["own_plugin"], true);
        g.post("/api/abilities/browser", json!({"on": false})).await;
        let kept = g.rt.plugins.lock().await.list_manifests();
        let kept = kept.iter().find(|m| m.name == PLUGIN_NAME).unwrap();
        assert_eq!(
            (kept.command.as_str(), kept.args.len()),
            ("/does/not/exist", 1)
        );
    }
}
