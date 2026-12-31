//! The local model must never outlive Modesty: it holds most of the graphics memory.
#![cfg(unix)]

use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const MODESTY: &str = env!("CARGO_BIN_EXE_modesty");

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(
            start.elapsed() < Duration::from_secs(40),
            "waited for: {what}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn write_program(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// Whether the process that wrote its number into the file still runs.
fn runs(pid_file: &Path) -> bool {
    std::fs::read_to_string(pid_file).is_ok_and(|pid| {
        Command::new("kill")
            .args(["-0", pid.trim()])
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success()
    })
}

fn guard(program: &Path) -> Child {
    Command::new(MODESTY)
        .arg("engine-guard")
        .arg(program)
        .args(["--flag", "a b"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap()
}

#[test]
fn the_guard_passes_the_output_and_exit_code_on_and_stops_when_its_input_closes() {
    let tmp = tempfile::tempdir().unwrap();
    let program = tmp.path().join("engine");
    write_program(&program, "#!/bin/sh\necho \"$1|$2\"\nexit 7\n");
    let mut child = guard(&program);
    let mut out = String::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut out)
        .unwrap();
    assert_eq!(out, "--flag|a b\n");
    assert_eq!(child.wait().unwrap().code(), Some(7));

    let pid_file = tmp.path().join("pid");
    write_program(
        &program,
        &format!(
            "#!/bin/sh\necho $$ > '{}'\nexec sleep 300\n",
            pid_file.display()
        ),
    );
    let mut child = guard(&program);
    wait_until("the engine to start", || runs(&pid_file));
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
    assert!(!runs(&pid_file));
}

#[test]
fn the_model_starts_with_modesty_and_ends_even_when_modesty_is_killed() {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (pid_file, model) = (tmp.path().join("pid"), tmp.path().join("model.gguf"));
    std::fs::write(&model, b"GGUF").unwrap();
    let engine = tmp.path().join("llama-server");
    write_program(
        &engine,
        &format!(
            r#"#!/usr/bin/env python3
import http.server, json, os, sys
value = lambda flag: sys.argv[sys.argv.index(flag) + 1]
class H(http.server.BaseHTTPRequestHandler):
    def log_message(self, *a): pass
    def do_GET(self):
        raw = json.dumps({{"data": [{{"id": value("--alias")}}]}}).encode()
        allowed = self.path == "/health" or self.headers.get("Authorization") == "Bearer " + os.environ["LLAMA_API_KEY"]
        self.send_response(200 if allowed else 401)
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)
server = http.server.ThreadingHTTPServer(("127.0.0.1", int(value("--port"))), H)
open({pid_file:?}, "w").write(str(os.getpid()))
server.serve_forever()
"#
        ),
    );
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let url = format!("http://127.0.0.1:{port}/v1");
    modesty_core::ModestyConfig {
        base_url: url.clone(),
        model: "local".to_string(),
        tir_mode: "off".to_string(),
        data_dir: data.to_string_lossy().into_owned(),
        cwd: tmp.path().to_string_lossy().into_owned(),
        ..Default::default()
    }
    .save_to(&data.join("config.toml"))
    .unwrap();
    std::fs::write(
        data.join("first_run_state.json"),
        serde_json::to_string(&serde_json::json!({
            "completed": true,
            "managed_engine": {
                "model_path": model,
                "served_model_id": "local",
                "settings": {"context_tokens": 8192, "parallel_chats": 1, "cache_type": "f16"},
                "base_url": url,
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let log = tmp.path().join("modesty.log");
    let started = |modesty: &mut Child| {
        wait_until("the model to start", || {
            if let Some(status) = modesty.try_wait().unwrap() {
                let said = std::fs::read_to_string(&log).unwrap();
                panic!("modesty ended with {status}: {said}");
            }
            runs(&pid_file)
        });
    };
    let start = || {
        Command::new(MODESTY)
            .arg("--data-dir")
            .arg(&data)
            .args(["serve", "--bind", "127.0.0.1:0"])
            .env("MODESTY_LLAMA_BIN", &engine)
            .env("HOME", tmp.path())
            .env_remove("MODESTY_BASE_URL")
            .env_remove("MODESTY_DATA_DIR")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&log).unwrap())
            .spawn()
            .unwrap()
    };
    // Killed, as the desktop app does when its window closes.
    let mut modesty = start();
    started(&mut modesty);
    modesty.kill().unwrap();
    modesty.wait().unwrap();
    wait_until("the model to end", || !runs(&pid_file));

    // Opened again, as after a restart of the computer. This time it is asked to close.
    std::fs::remove_file(&pid_file).unwrap();
    let mut modesty = start();
    started(&mut modesty);
    let asked = Command::new("kill")
        .args(["-TERM", &modesty.id().to_string()])
        .status()
        .unwrap();
    assert!(asked.success());
    modesty.wait().unwrap();
    wait_until("the model to end again", || !runs(&pid_file));
}
