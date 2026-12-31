use std::sync::atomic::{AtomicBool, Ordering};

use modesty_secrets::SecretVault;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::*;

/// A model server that offers `model`, until `on` is set to false.
async fn model_server(model: &'static str, owner: &'static str) -> (String, Arc<AtomicBool>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let on = Arc::new(AtomicBool::new(true));
    let still_on = Arc::clone(&on);
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut request = [0u8; 2048];
            let read = socket.read(&mut request).await.unwrap_or(0);
            let wants_models = String::from_utf8_lossy(&request[..read]).contains("/models ");
            let (line, body) = if wants_models && still_on.load(Ordering::SeqCst) {
                let entry = json!({"id": model, "owned_by": owner});
                ("200 OK", json!({"data": [entry]}).to_string())
            } else {
                ("404 Not Found", String::new())
            };
            let head = format!(
                "HTTP/1.1 {line}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = socket.write_all(format!("{head}{body}").as_bytes()).await;
        }
    });
    (url, on)
}

fn runtime(dir: &tempfile::TempDir, base_url: &str, model: &str) -> Arc<ModestyRuntime> {
    let cfg = ModestyConfig {
        base_url: base_url.to_string(),
        model: model.to_string(),
        data_dir: dir.path().to_string_lossy().into_owned(),
        cwd: dir.path().to_string_lossy().into_owned(),
        ..ModestyConfig::default()
    };
    ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap()
}

async fn look_again(rt: &ModestyRuntime) -> String {
    rt.model_search.lock().await.last = None;
    rt.find_model().await
}

#[test]
fn a_new_install_has_no_model() {
    assert_eq!(ModestyConfig::default().model, "");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    // Writes the settings like an earlier version did and reads them back.
    let load = |base_url: &str, model: &str| {
        let mut cfg = ModestyConfig::default();
        (cfg.base_url, cfg.model) = (base_url.to_string(), model.to_string());
        cfg.save_to(&path).unwrap();
        ModestyConfig::load(Some(&path)).unwrap().model
    };
    let assumed = "qwen4-35b-a3b";
    assert_eq!(
        load("http://127.0.0.1:8010/v1", assumed),
        "",
        "nobody chose this"
    );
    assert_eq!(load("http://127.0.0.1:8010/v1/", assumed), "");
    assert_eq!(load("http://127.0.0.1:8012/v1", assumed), assumed);
    assert_eq!(load("http://127.0.0.1:8010/v1", "my-model"), "my-model");
}

#[tokio::test]
async fn without_any_model_a_message_says_so_instead_of_asking_for_one() {
    let dir = tempfile::tempdir().unwrap();
    let rt = runtime(&dir, "http://127.0.0.1:9/v1", "");
    assert_eq!(rt.find_model().await, "");
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let session = rt.sessions.create_session("t").await.unwrap();
    let error = rt.run_turn(&session, "hello", tx).await.unwrap_err();
    assert!(
        error.to_string().contains("There is no model yet"),
        "{error:#}"
    );
}

#[tokio::test]
async fn uses_the_running_model_and_follows_its_server() {
    let dir = tempfile::tempdir().unwrap();
    let (url, on) = model_server("glimmer-1.5-abliterated", "barbatos-glimmer").await;
    let rt = runtime(&dir, &url, "");
    assert_eq!(rt.find_model().await, "glimmer-1.5-abliterated");
    assert_eq!(rt.basalt.tir_mode(), rt.config.tir_mode);
    assert_eq!(
        rt.basalt.fetch_status().await.model,
        "glimmer-1.5-abliterated"
    );

    // Saved settings leave it out, also when the settings page sends the shown name back.
    let mut cfg = rt.config.clone();
    rt.keep_model_in(&mut cfg).await;
    assert_eq!(cfg.model, "");
    rt.choose_model("glimmer-1.5-abliterated", &mut cfg).await;
    assert_eq!(cfg.model, "");

    on.store(false, Ordering::SeqCst);
    let after_one_miss = look_again(&rt).await;
    assert_eq!(after_one_miss, "glimmer-1.5-abliterated");
    assert_eq!(look_again(&rt).await, "");
    on.store(true, Ordering::SeqCst);
    assert_eq!(look_again(&rt).await, "glimmer-1.5-abliterated");
}

#[test]
fn only_the_server_from_the_settings_counts_as_set_up() {
    let cfg = ModestyConfig {
        base_url: "http://127.0.0.1:8010/v1/".to_string(),
        ..ModestyConfig::default()
    };
    let basalt = BasaltClient::new(&cfg);
    assert!(!basalt.on_found_server());
    point_at(&cfg, &basalt, "http://127.0.0.1:11434/v1", "off");
    assert!(basalt.on_found_server());
    point_at(&cfg, &basalt, &cfg.base_url, &cfg.tir_mode);
    assert!(!basalt.on_found_server());
}

#[tokio::test]
async fn another_kind_of_server_leaves_the_tools_to_modesty() {
    let dir = tempfile::tempdir().unwrap();
    let (url, _on) = model_server("qwen4:latest", "library").await;
    let rt = runtime(&dir, &url, "");
    assert_eq!(rt.find_model().await, "qwen4:latest");
    assert_eq!(rt.basalt.tir_mode(), "off");

    // A picked model stays, with the server that has it.
    let mut cfg = rt.config.clone();
    rt.choose_model("other:7b", &mut cfg).await;
    let saved = (
        cfg.model.as_str(),
        cfg.base_url.as_str(),
        cfg.tir_mode.as_str(),
    );
    assert_eq!(saved, ("other:7b", url.as_str(), "off"));
    assert_eq!(look_again(&rt).await, "other:7b");
}

#[tokio::test]
async fn a_chosen_model_is_never_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let (url, _on) = model_server("something-else", "library").await;
    let rt = runtime(&dir, &url, "my-model");
    assert_eq!(look_again(&rt).await, "my-model");
}
