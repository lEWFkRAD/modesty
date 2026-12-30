//! One Main chat for two computers: a home where Main lives, and a laptop that shows it.

use crate::main_home::MainHome;
use crate::tests::HeldModel;
use axum::http::StatusCode;
use modesty_core::store::SessionStore;
use modesty_core::{GatewayAuth, MainHomeConfig, ModestyConfig, ModestyRuntime};
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;

struct Computer {
    base: String,
    token: &'static str,
    chats: Arc<SessionStore>,
    server: tokio::task::JoinHandle<()>,
}

impl Computer {
    async fn start(
        listener: tokio::net::TcpListener,
        dir: &Path,
        token: &'static str,
        model: &str,
        main_home: Option<MainHomeConfig>,
    ) -> Self {
        std::fs::write(dir.join("gateway_token"), token).unwrap();
        let cfg = ModestyConfig {
            base_url: format!("{model}/v1"),
            model: "mock".to_string(),
            data_dir: dir.to_string_lossy().to_string(),
            cwd: dir.to_string_lossy().to_string(),
            gateway_auth: GatewayAuth::On,
            main_home,
            ..Default::default()
        };
        let vault = modesty_secrets::SecretVault::in_memory();
        let rt = ModestyRuntime::init(cfg, vault).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let chats = rt.sessions.clone();
        let app = crate::build_router(rt).into_make_service_with_connect_info::<SocketAddr>();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self {
            base,
            token,
            chats,
            server,
        }
    }

    fn get(&self, path: &str) -> reqwest::RequestBuilder {
        reqwest::Client::new()
            .get(format!("{}{path}", self.base))
            .bearer_auth(self.token)
    }

    fn post(&self, path: &str, body: Value) -> reqwest::RequestBuilder {
        reqwest::Client::new()
            .post(format!("{}{path}", self.base))
            .bearer_auth(self.token)
            .json(&body)
    }
}

async fn port() -> tokio::net::TcpListener {
    tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap()
}

async fn answer(request: reqwest::RequestBuilder) -> (StatusCode, Value) {
    let response = request.send().await.unwrap();
    let status = response.status();
    (status, response.json().await.unwrap_or_default())
}

fn home_config(url: String, token_file: &Path) -> MainHomeConfig {
    MainHomeConfig {
        name: "Onyx".to_string(),
        url,
        token_file: Some(token_file.to_string_lossy().to_string()),
        this_computer: Some("the laptop (ssh laptop)".to_string()),
    }
}

async fn texts(chats: &SessionStore, id: &str) -> Vec<String> {
    let messages = chats.get_messages(id).await.unwrap_or_default();
    messages.into_iter().map(|m| m.content).collect()
}

#[tokio::test]
async fn two_computers_share_one_main() {
    let model = HeldModel::start().await;
    let (home_dir, laptop_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let home = Computer::start(
        port().await,
        home_dir.path(),
        "home-token",
        &model.url,
        None,
    )
    .await;
    let settings = home_config(home.base.clone(), &home_dir.path().join("gateway_token"));
    let laptop = Computer::start(
        port().await,
        laptop_dir.path(),
        "laptop-token",
        &model.url,
        Some(settings.clone()),
    )
    .await;
    let (old_main, _) = laptop.chats.ensure_main_session().await.unwrap();

    // The laptop opens the Main of its home, and its own is a chat like any other.
    let (status, main) = answer(laptop.post("/api/sessions/main", json!({}))).await;
    assert_eq!(status, StatusCode::OK, "{main}");
    let id = main["id"].as_str().unwrap().to_string();
    assert_eq!(home.chats.ensure_main_session().await.unwrap().0, id);
    let (_, list) = answer(laptop.get("/api/sessions")).await;
    assert_eq!(list.as_array().map(Vec::len), Some(2));
    assert_eq!(
        (&list[0]["id"], &list[0]["main"]),
        (&json!(id), &json!(true))
    );
    assert_eq!(list[1]["id"], json!(old_main));
    assert_eq!(list[1]["title"], "Main, on this computer only");
    assert!(list[1].get("main").is_none());

    // A turn started on the laptop runs at home, with the settings of the home.
    let turn = laptop.post(
        "/api/chat",
        json!({ "session_id": id, "message": "sort the files", "model": "laptop-model" }),
    );
    let turn = tokio::spawn(async move { turn.send().await.unwrap().text().await.unwrap() });
    model.first_step.notified().await;
    tokio::time::sleep(std::time::Duration::from_millis(1600)).await;
    for computer in [&home, &laptop] {
        let (_, status) = answer(computer.get("/api/status")).await;
        assert_eq!(status["active_sessions"], json!([id]), "{}", computer.base);
    }
    let add = laptop.post(
        &format!("/api/sessions/{id}/add"),
        json!({ "message": "which day is it?" }),
    );
    let (status, joined) = answer(add).await;
    assert_eq!(
        (status, &joined["joined"]),
        (StatusCode::OK, &json!("turn"))
    );
    model.go_on.notify_one();
    let stream = turn.await.unwrap();
    assert!(stream.contains("Reply 1.") && stream.contains("Reply 2."));
    assert!(stream.contains("\"event\":\"done\""), "{stream}");
    let prompts = model.prompts();
    assert!(prompts[0].contains("on another computer: the laptop (ssh laptop)."));
    assert_eq!(model.models(), ["mock", "mock"]);

    let said = ["sort the files", "Reply 1.", "which day is it?", "Reply 2."];
    assert_eq!(texts(&home.chats, &id).await, said);
    assert!(texts(&laptop.chats, &id).await.is_empty());
    let (_, page) = answer(laptop.get(&format!("/api/sessions/{id}/messages"))).await;
    assert!(page.to_string().contains("which day is it?"), "{page}");
    let (_, found) = answer(laptop.get("/api/sessions?q=files")).await;
    assert_eq!(found[0]["id"], json!(id));

    // What Main made is found through the laptop, and other chats stay on the laptop.
    std::fs::write(home_dir.path().join("report.md"), "from home").unwrap();
    let path = home_dir.path().join("report.md");
    let file = laptop
        .get(&format!("/api/file?path={}", path.display()))
        .send()
        .await
        .unwrap();
    assert_eq!(file.status(), StatusCode::OK);
    assert_eq!(file.text().await.unwrap(), "from home");
    let (status, _) = answer(laptop.post("/api/ask/nobody-asked", json!({ "answer": "a" }))).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let own = laptop.post(
        "/api/chat",
        json!({ "session_id": old_main, "message": "only for the laptop" }),
    );
    own.send().await.unwrap().text().await.unwrap();
    assert_eq!(
        texts(&laptop.chats, &old_main).await,
        ["only for the laptop", "Reply 3."]
    );
    assert!(texts(&home.chats, &old_main).await.is_empty());
    // Both rows say what was said last, also the one of Main, which only its home knows.
    // The laptop asks for it again after a moment.
    tokio::time::sleep(std::time::Duration::from_millis(1600)).await;
    let (_, list) = answer(laptop.get("/api/sessions")).await;
    let line_of = |id: &str| {
        let mut rows = list.as_array().unwrap().iter();
        rows.find(|s| s["id"] == id).unwrap()["last_line"].clone()
    };
    assert_eq!(
        (line_of(&id), line_of(&old_main)),
        (json!("Reply 2."), json!("Reply 3."))
    );
    // A phone that knows both computers opens Main where it lives.
    let passed_on = |list: &Value| {
        let rows = list.as_array().unwrap().iter();
        rows.filter(|s| s["passed_on"] == true)
            .map(|s| s["id"].clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(passed_on(&list), [json!(id)]);
    let (_, at_home) = answer(home.get("/api/sessions")).await;
    assert!(passed_on(&at_home).is_empty());
    assert!(!model.prompts()[2].contains("on another computer"));

    // A picture in Main also loads through the laptop.
    let photo: modesty_core::ChatMessage = serde_json::from_value(json!({
        "role": "user", "content": "look", "images": ["data:image/png;base64,cG5n"]
    }))
    .unwrap();
    home.chats.append_message(&id, &photo).await.unwrap();
    let newest = format!("/api/sessions/{id}/messages?view=chat&limit=1");
    let (_, page) = answer(laptop.get(&newest)).await;
    let link = page["messages"][0]["images"][0].as_str().unwrap();
    let picture = laptop.get(link).send().await.unwrap();
    assert_eq!(picture.status(), StatusCode::OK, "{link}");
    assert_eq!(picture.bytes().await.unwrap(), "png");

    // The home goes away, and the laptop starts again meanwhile. Nothing meant for Main lands in
    // a chat on the laptop.
    home.server.abort();
    laptop.server.abort();
    drop(home);
    let laptop = Computer::start(
        port().await,
        laptop_dir.path(),
        "laptop-token",
        &model.url,
        Some(settings),
    )
    .await;
    for (path, body) in [
        ("/api/sessions/main", json!({})),
        ("/api/chat", json!({ "session_id": id, "message": "lost?" })),
    ] {
        let (status, refused) = answer(laptop.post(path, body)).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY, "{path}");
        let error = refused["error"].as_str().unwrap();
        assert!(error.contains("Onyx does not answer"), "{error}");
    }
    assert!(texts(&laptop.chats, &id).await.is_empty());
    let (status, list) = answer(laptop.get("/api/sessions")).await;
    assert_eq!((status, &list[0]["id"]), (StatusCode::OK, &json!(old_main)));
    laptop.server.abort();
}

/// A mistake in the settings must not make two gateways ask each other forever.
#[tokio::test]
async fn two_homes_that_name_each_other_still_answer() {
    let (one, two) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (first, second) = (port().await, port().await);
    let url = |l: &tokio::net::TcpListener| format!("http://{}", l.local_addr().unwrap());
    let to_first = home_config(url(&first), &one.path().join("gateway_token"));
    let to_second = home_config(url(&second), &two.path().join("gateway_token"));
    std::fs::write(two.path().join("gateway_token"), "two").unwrap();
    let dead = "http://127.0.0.1:9";
    let first = Computer::start(first, one.path(), "one", dead, Some(to_second)).await;
    let second = Computer::start(second, two.path(), "two", dead, Some(to_first)).await;
    let (status, main) = answer(first.post("/api/sessions/main", json!({}))).await;
    assert_eq!(status, StatusCode::OK);
    let (own, _) = second.chats.ensure_main_session().await.unwrap();
    assert_eq!(main["id"], json!(own));
    first.server.abort();
    second.server.abort();
}

#[test]
fn the_token_goes_only_where_nobody_can_read_it() {
    let dir = tempfile::tempdir().unwrap();
    let accepted = |url: &str| {
        let settings = home_config(url.to_string(), &dir.path().join("none"));
        MainHome::from_config(&settings, dir.path().to_path_buf()).is_some()
    };
    for url in [
        "https://onyx.example.ts.net",
        "http://127.0.0.1:8791/",
        "http://localhost:8791",
        "http://[::1]:8791",
    ] {
        assert!(accepted(url), "{url}");
    }
    for url in [
        "http://onyx.example.ts.net",
        "http://127.0.0.1.example.com",
        "http://10.0.0.5:8790",
        "ftp://127.0.0.1",
        "onyx",
        "",
    ] {
        assert!(!accepted(url), "{url}");
    }
}
