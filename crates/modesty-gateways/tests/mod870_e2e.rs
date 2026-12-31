//! Black-box acceptance suite for MOD-870 (MOD-871 & MOD-872) over gateway HTTP/SSE routes.
//!
//! Covers:
//! 1. First-run hardware inspection and external recommendation dataset filtering (including
//!    Muse Glimmer and Qwen4) across multiple GPU profiles (`rtxpro6000` and `rtx3060-12g`) via
//!    `GET /api/setup/status`, `GET /api/setup/hardware`, and `GET /api/setup/recommendations`.
//! 2. Fail-closed SHA-256 tamper rejection (`.part` deleted, target `.basalt` absent, Barbatos
//!    not launched) followed by valid HF download -> atomic install -> mock Barbatos launch
//!    (`/health` + `/v1/models`) -> answering `/api/chat` SSE session without leaving the flow.
//! 3. Weekly unmetered Wi-Fi dataset refresh updating cached recommendations without rebuild
//!    (plus metered skip) and `MODESTY_OFFLINE=1` offline fallback with zero errors.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use modesty_core::{
    load_bundled_dataset, sha256_bytes, CpuProbe, DiskProbe, GpuProbe, HardwareProfileProbe,
    ModestyConfig, ModestyRuntime, RamProbe, RecommendationDataset, ENV_ALLOW_LOCAL_HF,
    ENV_BARBATOS_BIN, ENV_BARBATOS_CONFIG_DIR, ENV_HF_BASE_URL, ENV_LLAMA_BIN, WEEKLY_REFRESH_SECS,
};
use modesty_gateways::{build_router_with_state, AppState};
use modesty_secrets::SecretVault;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// The list from the time when setup only installed Barbatos packs, as a list that was fetched
/// later than the one in the program.
fn barbatos_dataset() -> RecommendationDataset {
    let mut ds: RecommendationDataset = serde_json::from_str(include_str!(
        "../../modesty-core/testdata/barbatos-recommendations.json"
    ))
    .unwrap();
    ds.dataset_version = "2099.12.21.1".to_string();
    ds
}

fn save_dataset(data_dir: &Path, ds: &RecommendationDataset) {
    std::fs::write(
        data_dir.join("model-recommendations.json"),
        serde_json::to_string_pretty(ds).unwrap(),
    )
    .unwrap();
}

fn env_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

struct EnvRestoreGuard {
    saved: Vec<(&'static str, Option<String>)>,
}

impl EnvRestoreGuard {
    fn new(keys: &[&'static str]) -> Self {
        let saved = keys.iter().map(|&k| (k, std::env::var(k).ok())).collect();
        Self { saved }
    }

    fn set(&self, key: &str, val: impl AsRef<std::ffi::OsStr>) {
        std::env::set_var(key, val);
    }

    fn remove(&self, key: &str) {
        std::env::remove_var(key);
    }
}

impl Drop for EnvRestoreGuard {
    fn drop(&mut self) {
        for (k, prev) in &self.saved {
            match prev {
                Some(v) => std::env::set_var(k, v),
                None => std::env::remove_var(k),
            }
        }
    }
}

fn rtx_pro_6000_probe(target: &Path) -> HardwareProfileProbe {
    HardwareProfileProbe {
        os: "linux".to_string(),
        arch: "x86_64".to_string(),
        cpu: CpuProbe {
            model: "AMD Ryzen Threadripper 7970X 32-Cores".to_string(),
            physical_cores: 32,
            logical_cores: 64,
        },
        ram: RamProbe {
            total_mib: 131_072,
            available_mib: 120_000,
        },
        gpus: vec![GpuProbe {
            name: "NVIDIA RTX PRO 6000 Blackwell Workstation Edition".to_string(),
            vendor: "nvidia".to_string(),
            backend: "cuda".to_string(),
            arch_tag: Some("sm_120".to_string()),
            mac_silicon_tier: None,
            vram_total_mib: 97_887,
            vram_free_mib: 94_000,
            compute_cap: Some("12.0".to_string()),
            driver_version: Some("615.71.09".to_string()),
        }],
        disk: DiskProbe {
            target_path: target.to_path_buf(),
            total_bytes: 1_000_000_000_000,
            free_bytes: 500_000_000_000,
        },
    }
}

fn rtx_3060_12g_probe(target: &Path) -> HardwareProfileProbe {
    HardwareProfileProbe {
        os: "linux".to_string(),
        arch: "x86_64".to_string(),
        cpu: CpuProbe {
            model: "Intel Core i5-12400".to_string(),
            physical_cores: 6,
            logical_cores: 12,
        },
        ram: RamProbe {
            total_mib: 32_768,
            available_mib: 24_000,
        },
        gpus: vec![GpuProbe {
            name: "NVIDIA GeForce RTX 3060".to_string(),
            vendor: "nvidia".to_string(),
            backend: "cuda".to_string(),
            arch_tag: Some("sm_86".to_string()),
            mac_silicon_tier: None,
            vram_total_mib: 12_288,
            vram_free_mib: 11_800,
            compute_cap: Some("8.6".to_string()),
            driver_version: Some("560.35.03".to_string()),
        }],
        disk: DiskProbe {
            target_path: target.to_path_buf(),
            total_bytes: 500_000_000_000,
            free_bytes: 180_000_000_000,
        },
    }
}

async fn spawn_mock_hf_server(
    routes: HashMap<String, Vec<u8>>,
) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock HF listener");
    let addr = listener.local_addr().expect("mock HF addr");
    let shared = Arc::new(routes);

    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let table = Arc::clone(&shared);
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/");
                if let Some(body) = table.get(path) {
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = sock.write_all(hdr.as_bytes()).await;
                    let _ = sock.write_all(body).await;
                } else {
                    let msg = b"Not Found";
                    let hdr = format!(
                        "HTTP/1.1 404 Not Found\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        msg.len()
                    );
                    let _ = sock.write_all(hdr.as_bytes()).await;
                    let _ = sock.write_all(msg).await;
                }
            });
        }
    });

    (format!("http://{addr}"), handle)
}

#[cfg(unix)]
/// Stands in for both engines.
fn write_mock_barbatos_binary(dir: &Path, launch_log: &Path, reply_marker: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let bin_path = dir.join("mock_barbatos");
    let script = format!(
        r#"#!/usr/bin/env python3
import http.server
import json
import os
import sys

args = sys.argv[1:]
with open({launch_log:?}, "a", encoding="utf-8") as f:
    f.write("LAUNCH " + " ".join(args) + "\n")

bind = "127.0.0.1:8012"
served_model = "qwen4-35b-a3b"
for i, a in enumerate(args):
    if a == "--bind" and i + 1 < len(args):
        bind = args[i + 1]
    elif a == "--model" and i + 1 < len(args):
        model_path = args[i + 1]
        if "Glimmer" in model_path:
            served_model = "glimmer-1.5-abliterated"
    elif a == "--port" and i + 1 < len(args):
        bind = "127.0.0.1:" + args[i + 1]
    elif a == "--alias" and i + 1 < len(args):
        served_model = args[i + 1]

host, port_s = bind.rsplit(":", 1)

class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def refused(self):
        key = os.environ.get("LLAMA_API_KEY")
        if not key or self.path == "/health" or self.headers.get("Authorization") == "Bearer " + key:
            return False
        self.send_response(401)
        self.end_headers()
        return True

    def do_GET(self):
        if self.refused():
            return
        with open({launch_log:?}, "a", encoding="utf-8") as f:
            f.write("GET " + self.path + "\n")
        if self.path == "/health":
            body = json.dumps({{"ok": True}}).encode("utf-8")
        elif self.path == "/v1/models":
            body = json.dumps({{"data": [{{"id": served_model, "owned_by": "barbatos"}}]}}).encode("utf-8")
        elif self.path == "/v1/status":
            body = json.dumps({{"loaded": True, "model": served_model}}).encode("utf-8")
        else:
            self.send_response(404)
            self.end_headers()
            return
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        length = int(self.headers.get("Content-Length", "0"))
        raw = self.rfile.read(length) if length > 0 else b"{{}}"
        req = json.loads(raw.decode("utf-8") or "{{}}")
        req_model = req.get("model") or served_model
        with open({launch_log:?}, "a", encoding="utf-8") as f:
            tir = str(self.headers.get("X-Basalt-TIR"))
            tools = len(req.get("tools") or [])
            f.write(f"POST {{self.path}} model={{req_model}} tir={{tir}} tools={{tools}}\n")
        if self.refused():
            return
        if self.path != "/v1/chat/completions":
            self.send_response(404)
            self.end_headers()
            return
        chunk1 = json.dumps({{
            "id": "chatcmpl-mock-1",
            "object": "chat.completion.chunk",
            "model": req_model,
            "choices": [{{"index": 0, "delta": {{"role": "assistant", "content": {reply_marker:?} + " (" + req_model + ")"}}, "finish_reason": None}}]
        }})
        chunk2 = json.dumps({{
            "id": "chatcmpl-mock-1",
            "object": "chat.completion.chunk",
            "model": req_model,
            "choices": [{{"index": 0, "delta": {{}}, "finish_reason": "stop"}}]
        }})
        sse = (f"data: {{chunk1}}\n\ndata: {{chunk2}}\n\ndata: [DONE]\n\n").encode("utf-8")
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Cache-Control", "no-cache")
        self.send_header("Content-Length", str(len(sse)))
        self.end_headers()
        self.wfile.write(sse)

server = http.server.ThreadingHTTPServer((host, int(port_s)), Handler)
server.serve_forever()
"#
    );
    std::fs::write(&bin_path, script).expect("write mock barbatos script");
    std::fs::set_permissions(&bin_path, std::fs::Permissions::from_mode(0o755))
        .expect("chmod mock barbatos");
    bin_path
}

async fn poll_setup_job(http: &reqwest::Client, base: &str, job_id: &str) -> Value {
    for _ in 0..120 {
        let resp: Value = http
            .get(format!("{base}/api/setup/progress/{job_id}"))
            .send()
            .await
            .expect("poll setup progress")
            .json()
            .await
            .expect("progress json");
        if resp["job"]["done"] == true {
            return resp["job"].clone();
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("setup job {job_id} did not finish within timeout");
}

async fn spawn_gateway_server(
    data_dir: &Path,
    packs_dir: &Path,
) -> (String, AppState, tokio::task::JoinHandle<()>) {
    let cfg = ModestyConfig {
        data_dir: data_dir.to_string_lossy().into_owned(),
        cwd: data_dir.to_string_lossy().into_owned(),
        packs_dir: Some(packs_dir.to_string_lossy().into_owned()),
        tir_mode: "off".to_string(),
        ..ModestyConfig::default()
    };
    let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).expect("init runtime");
    let state = AppState::new(rt);
    let app = build_router_with_state(state.clone());
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind gateway listener");
    let addr = listener.local_addr().expect("gateway addr");
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), state, handle)
}

#[tokio::test]
async fn setup_hardware_inspection_and_external_dataset_filtering_across_gpu_profiles() {
    let _guard = env_lock().lock().await;
    let env_guard = EnvRestoreGuard::new(&[
        "MODESTY_MOCK_HARDWARE_JSON",
        "MODESTY_OFFLINE",
        "MODESTY_NETWORK_METERED",
        "MODESTY_RECOMMENDATIONS_URL",
    ]);
    env_guard.set("MODESTY_OFFLINE", "1");

    let tmp = tempfile::tempdir().expect("tempdir");
    let data_dir = tmp.path().join("data");
    let packs_dir = tmp.path().join("packs");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&packs_dir).unwrap();
    save_dataset(&data_dir, &barbatos_dataset());

    let (base, _state, gw_handle) = spawn_gateway_server(&data_dir, &packs_dir).await;
    let http = reqwest::Client::new();

    // 1. Initial status reports first_run_needed = true and zero installed packs.
    let status: Value = http
        .get(format!("{base}/api/setup/status"))
        .send()
        .await
        .expect("GET /api/setup/status")
        .json()
        .await
        .expect("status json");
    assert_eq!(status["ok"], true);
    assert_eq!(status["first_run_needed"], true);
    assert!(status["installed_packs"].as_array().unwrap().is_empty());

    // 2. Profile A: Blackwell RTX PRO 6000 (96 GB) -> Muse Glimmer & Qwen4 both compatible & recommended.
    let p6000 = rtx_pro_6000_probe(&packs_dir);
    env_guard.set(
        "MODESTY_MOCK_HARDWARE_JSON",
        serde_json::to_string(&p6000).unwrap(),
    );

    let hw_6000: Value = http
        .get(format!("{base}/api/setup/hardware"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        hw_6000["hardware"]["gpus"][0]["name"],
        "NVIDIA RTX PRO 6000 Blackwell Workstation Edition"
    );
    assert_eq!(hw_6000["hardware"]["gpus"][0]["vram_total_mib"], 97_887);
    assert!(hw_6000["hardware"]["ram"]["total_mib"].as_u64().unwrap() > 0);
    assert!(
        hw_6000["hardware"]["cpu"]["logical_cores"]
            .as_u64()
            .unwrap()
            == 64
    );
    assert!(hw_6000["hardware"]["disk"]["free_bytes"].as_u64().unwrap() > 0);

    let rec_6000: Value = http
        .get(format!("{base}/api/setup/recommendations?refresh=0"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(rec_6000["matched_tier"]["tier_id"], "nvidia-blackwell-96g");
    let packs_6000 = rec_6000["packs"].as_array().unwrap();
    let glimmer_6000 = packs_6000
        .iter()
        .find(|p| p["pack"]["family"] == "muse_glimmer")
        .expect("Muse Glimmer entry present");
    assert_eq!(glimmer_6000["compatible"], true);
    assert_eq!(glimmer_6000["recommended"], true);
    assert!(!glimmer_6000["tradeoffs"]["note"]
        .as_str()
        .unwrap()
        .is_empty());

    let qwen_6000 = packs_6000
        .iter()
        .find(|p| p["pack"]["pack_id"] == "qwen4-35b-a3b-nvfp4-q8coda")
        .expect("Qwen4 entry present");
    assert_eq!(qwen_6000["compatible"], true);
    assert_eq!(qwen_6000["recommended"], true);

    // 3. Profile B: RTX 3060 12 GB -> Muse Glimmer incompatible with VRAM reason; Qwen4 compact compatible.
    let p3060 = rtx_3060_12g_probe(&packs_dir);
    env_guard.set(
        "MODESTY_MOCK_HARDWARE_JSON",
        serde_json::to_string(&p3060).unwrap(),
    );

    let hw_3060: Value = http
        .get(format!("{base}/api/setup/hardware"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        hw_3060["hardware"]["gpus"][0]["name"],
        "NVIDIA GeForce RTX 3060"
    );
    assert_eq!(hw_3060["hardware"]["gpus"][0]["vram_total_mib"], 12_288);

    let rec_3060: Value = http
        .get(format!("{base}/api/setup/recommendations?refresh=0"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(rec_3060["matched_tier"]["tier_id"], "nvidia-ampere-12g");
    let packs_3060 = rec_3060["packs"].as_array().unwrap();
    let glimmer_3060 = packs_3060
        .iter()
        .find(|p| p["pack"]["pack_id"] == "muse-glimmer-1.5-30b-nvfp4")
        .unwrap();
    assert_eq!(glimmer_3060["compatible"], false);
    assert!(glimmer_3060["fit_reason"]
        .as_str()
        .unwrap()
        .contains("20.0 GiB VRAM"));
    let qwen_compact_3060 = packs_3060
        .iter()
        .find(|p| p["pack"]["pack_id"] == "qwen4-35b-a3b-compact-nvfp4")
        .unwrap();
    assert_eq!(qwen_compact_3060["compatible"], true);
    assert_eq!(qwen_compact_3060["recommended"], true);

    gw_handle.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn setup_tamper_rejection_and_valid_install_launch_and_chat_in_flow() {
    let _guard = env_lock().lock().await;
    let env_guard = EnvRestoreGuard::new(&[
        "MODESTY_MOCK_HARDWARE_JSON",
        "MODESTY_OFFLINE",
        ENV_HF_BASE_URL,
        ENV_ALLOW_LOCAL_HF,
        ENV_BARBATOS_BIN,
        ENV_BARBATOS_CONFIG_DIR,
    ]);
    env_guard.set("MODESTY_OFFLINE", "1");

    let tmp = tempfile::tempdir().expect("tempdir");
    let data_dir = tmp.path().join("data");
    let packs_dir = tmp.path().join("packs");
    let barbatos_cfg = tmp.path().join("barbatos-cfg");
    let launch_log = tmp.path().join("barbatos_launch.log");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&packs_dir).unwrap();

    let mock_bin = write_mock_barbatos_binary(tmp.path(), &launch_log, "MOD870_E2E_REPLY");
    env_guard.set(ENV_BARBATOS_BIN, &mock_bin);
    env_guard.set(ENV_BARBATOS_CONFIG_DIR, &barbatos_cfg);

    let qwen_payload = b"BASALTMF-QWEN4-MOCK-WEIGHTS-V1".to_vec();
    let qwen_sha = sha256_bytes(&qwen_payload);
    let compact_payload = b"BASALTMF-QWEN4-COMPACT-MOCK-WEIGHTS-V1".to_vec();
    let compact_sha = sha256_bytes(&compact_payload);

    let mut routes = HashMap::new();
    routes.insert(
        "/lEWFkRAD/Barbatos-Packs/resolve/main/Qwen4-35B-A3B-Obliterated-NVFP4-q8coda.basalt"
            .to_string(),
        qwen_payload.clone(),
    );
    routes.insert(
        "/lEWFkRAD/Barbatos-Packs/resolve/main/Qwen4-35B-A3B-Compact-NVFP4.basalt".to_string(),
        compact_payload.clone(),
    );
    let (hf_url, hf_handle) = spawn_mock_hf_server(routes).await;
    env_guard.set(ENV_HF_BASE_URL, &hf_url);
    env_guard.set(ENV_ALLOW_LOCAL_HF, "1");

    // Seed dataset with a TAMPERED sha256 first to prove fail-closed rejection.
    let mut ds = barbatos_dataset();
    {
        let p = ds
            .packs
            .iter_mut()
            .find(|p| p.pack_id == "qwen4-35b-a3b-nvfp4-q8coda")
            .unwrap();
        p.sha256 = "f".repeat(64);
        p.size_bytes = qwen_payload.len() as u64;
    }
    {
        let p = ds
            .packs
            .iter_mut()
            .find(|p| p.pack_id == "qwen4-35b-a3b-compact-nvfp4")
            .unwrap();
        p.sha256 = compact_sha.clone();
        p.size_bytes = compact_payload.len() as u64;
        p.status = "verified".to_string();
    }
    std::fs::write(
        data_dir.join("model-recommendations.json"),
        serde_json::to_string_pretty(&ds).unwrap(),
    )
    .unwrap();

    env_guard.set(
        "MODESTY_MOCK_HARDWARE_JSON",
        serde_json::to_string(&rtx_pro_6000_probe(&packs_dir)).unwrap(),
    );

    let (base, state, gw_handle) = spawn_gateway_server(&data_dir, &packs_dir).await;
    let http = reqwest::Client::new();

    // 1. Tampered SHA-256 must fail closed, delete .part, leave target absent, and NOT launch Barbatos.
    let bad_start: Value = http
        .post(format!("{base}/api/setup/install"))
        .json(&json!({
            "pack_id": "qwen4-35b-a3b-nvfp4-q8coda",
            "port": 0,
            "launch_engine": true
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bad_job = poll_setup_job(&http, &base, bad_start["job_id"].as_str().unwrap()).await;
    assert_eq!(
        bad_job["stage"], "error",
        "tampered install must error: {bad_job}"
    );
    assert!(
        bad_job["error"].as_str().unwrap_or("").contains("SHA-256"),
        "expected SHA-256 failure reason: {bad_job}"
    );
    let qwen_target = packs_dir.join("Qwen4-35B-A3B-Obliterated-NVFP4-q8coda.basalt");
    let qwen_part = packs_dir.join("Qwen4-35B-A3B-Obliterated-NVFP4-q8coda.basalt.part");
    assert!(
        !qwen_part.exists(),
        ".part file must be deleted on mismatch"
    );
    assert!(!qwen_target.exists(), "target pack must remain absent");
    assert!(
        !launch_log.exists(),
        "Barbatos must NOT be launched on SHA-256 mismatch"
    );

    // 2. Fix dataset SHA-256 to match valid payload and install + launch Barbatos in-flow.
    ds.dataset_version = "2099.12.21.2".to_string();
    ds.packs
        .iter_mut()
        .find(|p| p.pack_id == "qwen4-35b-a3b-nvfp4-q8coda")
        .unwrap()
        .sha256 = qwen_sha.clone();
    std::fs::write(
        data_dir.join("model-recommendations.json"),
        serde_json::to_string_pretty(&ds).unwrap(),
    )
    .unwrap();

    let ok_start: Value = http
        .post(format!("{base}/api/setup/install"))
        .json(&json!({
            "pack_id": "qwen4-35b-a3b-nvfp4-q8coda",
            "port": 0,
            "launch_engine": true
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ok_job = poll_setup_job(&http, &base, ok_start["job_id"].as_str().unwrap()).await;
    assert_eq!(ok_job["stage"], "ready", "valid install failed: {ok_job}");
    assert_eq!(ok_job["result"]["engine_launched"], true);
    assert_eq!(ok_job["result"]["sha256"], qwen_sha);
    assert!(qwen_target.is_file());
    assert!(barbatos_cfg.join("active-profile.json").is_file());

    let log_text = std::fs::read_to_string(&launch_log).expect("mock barbatos launch log");
    assert!(log_text.contains("GET /health"));
    assert!(log_text.contains("GET /v1/models"));

    // 3. Complete setup and immediately chat on the SAME gateway router without restarting.
    let complete: Value = http
        .post(format!("{base}/api/setup/complete"))
        .json(&json!({ "pack_id": "qwen4-35b-a3b-nvfp4-q8coda" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(complete["first_run_state"]["completed"], true);

    let session: Value = http
        .post(format!("{base}/api/sessions"))
        .json(&json!({ "origin": "desktop" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sid = session["id"].as_str().expect("session id");

    let chat_resp = http
        .post(format!("{base}/api/chat"))
        .json(&json!({
            "session_id": sid,
            "message": "Confirm readiness.",
            "thinking_level": "off"
        }))
        .send()
        .await
        .expect("POST /api/chat");
    assert_eq!(chat_resp.status(), reqwest::StatusCode::OK);
    let sse_text = chat_resp.text().await.expect("chat SSE body");
    assert!(
        sse_text.contains("MOD870_E2E_REPLY"),
        "expected answering assistant SSE output, got: {sse_text}"
    );
    assert!(
        sse_text.contains("\"event\":\"done\""),
        "expected SSE done terminal event, got: {sse_text}"
    );

    // 4. Switch to second GPU profile (RTX 3060 12GB) and install + launch its compact Qwen4 pack.
    env_guard.set(
        "MODESTY_MOCK_HARDWARE_JSON",
        serde_json::to_string(&rtx_3060_12g_probe(&packs_dir)).unwrap(),
    );
    let start_3060: Value = http
        .post(format!("{base}/api/setup/install"))
        .json(&json!({
            "pack_id": "qwen4-35b-a3b-compact-nvfp4",
            "port": 0,
            "launch_engine": true
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let job_3060 = poll_setup_job(&http, &base, start_3060["job_id"].as_str().unwrap()).await;
    assert_eq!(
        job_3060["stage"], "ready",
        "3060 install failed: {job_3060}"
    );
    assert_eq!(job_3060["result"]["sha256"], compact_sha);
    assert!(packs_dir
        .join("Qwen4-35B-A3B-Compact-NVFP4.basalt")
        .is_file());

    state.setup.engine.stop().await;
    gw_handle.abort();
    hf_handle.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn setup_downloads_a_llama_model_starts_it_and_chats_with_tools_in_modesty() {
    let _guard = env_lock().lock().await;
    let env_guard = EnvRestoreGuard::new(&[
        "MODESTY_MOCK_HARDWARE_JSON",
        "MODESTY_OFFLINE",
        ENV_HF_BASE_URL,
        ENV_ALLOW_LOCAL_HF,
        ENV_LLAMA_BIN,
        ENV_BARBATOS_CONFIG_DIR,
    ]);
    env_guard.set("MODESTY_OFFLINE", "1");
    let tmp = tempfile::tempdir().expect("tempdir");
    let data_dir = tmp.path().join("data");
    let packs_dir = tmp.path().join("packs");
    let barbatos_cfg = tmp.path().join("barbatos-cfg");
    let launch_log = tmp.path().join("launch.log");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&packs_dir).unwrap();
    let mock_bin = write_mock_barbatos_binary(tmp.path(), &launch_log, "LLAMA_REPLY");
    env_guard.set(ENV_LLAMA_BIN, &mock_bin);
    env_guard.set(ENV_BARBATOS_CONFIG_DIR, &barbatos_cfg);

    // The shipped list with small files in place of the real ones.
    let mut ds = load_bundled_dataset().unwrap();
    ds.dataset_version = "2099.12.21.1".to_string();
    let pack = ds
        .packs
        .iter_mut()
        .find(|p| p.pack_id == "gemma-4-12b-qat-q4")
        .unwrap();
    let (model, pictures) = (b"GGUF model".to_vec(), b"GGUF pictures".to_vec());
    pack.sha256 = sha256_bytes(&model);
    pack.size_bytes = model.len() as u64;
    let vision = pack.vision.as_mut().unwrap();
    vision.sha256 = sha256_bytes(&pictures);
    vision.size_bytes = pictures.len() as u64;
    let root = format!(
        "/{}/resolve/{}",
        pack.hf_repo.as_ref().unwrap(),
        pack.hf_revision.as_ref().unwrap()
    );
    let mut routes = HashMap::new();
    routes.insert(format!("{root}/{}", vision.hf_subpath), pictures);
    routes.insert(format!("{root}/{}", pack.hf_subpath), model);
    save_dataset(&data_dir, &ds);
    let (hf_url, hf_handle) = spawn_mock_hf_server(routes).await;
    env_guard.set(ENV_HF_BASE_URL, &hf_url);
    env_guard.set(ENV_ALLOW_LOCAL_HF, "1");
    env_guard.set(
        "MODESTY_MOCK_HARDWARE_JSON",
        serde_json::to_string(&rtx_3060_12g_probe(&packs_dir)).unwrap(),
    );

    let (base, state, gw_handle) = spawn_gateway_server(&data_dir, &packs_dir).await;
    let http = reqwest::Client::new();
    let recs: Value = http
        .get(format!("{base}/api/setup/recommendations?refresh=0"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(recs["packs"][0]["pack"]["pack_id"], "gemma-4-12b-qat-q4");
    assert_eq!(recs["packs"][0]["recommended"], true);

    let start: Value = http
        .post(format!("{base}/api/setup/install"))
        .json(&json!({ "pack_id": "gemma-4-12b-qat-q4", "port": 0, "launch_engine": true }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let job = poll_setup_job(&http, &base, start["job_id"].as_str().unwrap()).await;
    assert_eq!(job["stage"], "ready", "{job}");
    assert_eq!(job["result"]["engine_launched"], true);
    assert!(!barbatos_cfg.exists(), "wrote a Barbatos profile");
    let launched = std::fs::read_to_string(&launch_log).unwrap();
    assert!(launched.contains("--alias gemma-4-12b"), "{launched}");
    assert!(launched.contains("--mmproj"), "{launched}");

    let _: Value = http
        .post(format!("{base}/api/setup/complete"))
        .json(&json!({ "pack_id": "gemma-4-12b-qat-q4" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    // What Modesty starts the model from the next time.
    let saved: Value = serde_json::from_str(
        &std::fs::read_to_string(data_dir.join("first_run_state.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(saved["completed"], true);
    assert_eq!(saved["managed_engine"]["served_model_id"], "gemma-4-12b");
    assert_eq!(
        saved["managed_engine"]["base_url"],
        job["result"]["base_url"]
    );

    let session: Value = http
        .post(format!("{base}/api/sessions"))
        .json(&json!({ "origin": "desktop" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let reply = http
        .post(format!("{base}/api/chat"))
        .json(&json!({
            "session_id": session["id"],
            "message": "List the files in this folder.",
        }))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(reply.contains("LLAMA_REPLY"), "{reply}");
    // In the same Modesty that was set up for Barbatos a moment ago.
    let asked = std::fs::read_to_string(&launch_log).unwrap();
    let chat = asked
        .lines()
        .find(|l| l.starts_with("POST /v1/chat/completions"))
        .unwrap();
    assert!(chat.contains("model=gemma-4-12b tir=off"), "{chat}");
    assert!(!chat.ends_with("tools=0"), "{chat}");

    state.setup.engine.stop().await;
    gw_handle.abort();
    hf_handle.abort();
}

#[tokio::test]
async fn weekly_wifi_refresh_metered_skip_and_offline_fallback_via_gateway() {
    let _guard = env_lock().lock().await;
    let env_guard = EnvRestoreGuard::new(&[
        "MODESTY_MOCK_HARDWARE_JSON",
        "MODESTY_RECOMMENDATIONS_URL",
        "MODESTY_NETWORK_METERED",
        "MODESTY_OFFLINE",
    ]);

    let tmp = tempfile::tempdir().expect("tempdir");
    let data_dir = tmp.path().join("data");
    let packs_dir = tmp.path().join("packs");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&packs_dir).unwrap();

    env_guard.set(
        "MODESTY_MOCK_HARDWARE_JSON",
        serde_json::to_string(&rtx_pro_6000_probe(&packs_dir)).unwrap(),
    );

    let mut refreshed_ds = load_bundled_dataset().unwrap();
    refreshed_ds.dataset_version = "2099.06.01.1".to_string();
    refreshed_ds.packs[0].plain_note =
        "Refreshed over weekly Wi-Fi check without rebuilding binary.".to_string();
    let ds_body = serde_json::to_string_pretty(&refreshed_ds).unwrap();

    let ds_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ds_addr = ds_listener.local_addr().unwrap();
    let ds_url = format!("http://{ds_addr}/model-recommendations.v2.json");
    let ds_server = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = ds_listener.accept().await else {
                break;
            };
            let body = ds_body.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let _ = sock.read(&mut buf).await;
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nETag: \"v2099-06\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(hdr.as_bytes()).await;
                let _ = sock.write_all(body.as_bytes()).await;
            });
        }
    });

    env_guard.remove("MODESTY_OFFLINE");
    env_guard.set("MODESTY_RECOMMENDATIONS_URL", &ds_url);

    let (base, _state, gw_handle) = spawn_gateway_server(&data_dir, &packs_dir).await;
    let http = reqwest::Client::new();

    // 1. Metered connection skips refresh even when forced.
    env_guard.set("MODESTY_NETWORK_METERED", "1");
    let metered_resp: Value = http
        .get(format!("{base}/api/setup/recommendations?refresh=1"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(metered_resp["ok"], true);
    assert_eq!(metered_resp["skipped_metered"], true);
    assert_eq!(metered_resp["refreshed"], false);
    assert!(!data_dir.join("model-recommendations.json").exists());

    // 2. Unmetered Wi-Fi + stale (> 7 days) meta triggers automatic weekly update on refresh=0.
    let now_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let stale_meta = json!({
        "last_checked_unix": now_unix.saturating_sub(WEEKLY_REFRESH_SECS + 120),
        "dataset_version": load_bundled_dataset().unwrap().dataset_version,
        "etag": null,
        "source_url": ds_url,
    });
    std::fs::write(
        data_dir.join("model-recommendations-meta.json"),
        serde_json::to_string_pretty(&stale_meta).unwrap(),
    )
    .unwrap();

    env_guard.set("MODESTY_NETWORK_METERED", "0");
    let wifi_resp: Value = http
        .get(format!("{base}/api/setup/recommendations?refresh=0"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(wifi_resp["ok"], true);
    assert_eq!(wifi_resp["refreshed"], true);
    assert_eq!(wifi_resp["dataset_version"], "2099.06.01.1");
    assert_eq!(
        wifi_resp["packs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["pack"]["pack_id"] == refreshed_ds.packs[0].pack_id)
            .unwrap()["tradeoffs"]["note"],
        "Refreshed over weekly Wi-Fi check without rebuilding binary."
    );

    // 3. MODESTY_OFFLINE=1 + unreachable URL serves last fetched cached copy with zero errors.
    env_guard.set("MODESTY_OFFLINE", "1");
    env_guard.set(
        "MODESTY_RECOMMENDATIONS_URL",
        "http://127.0.0.1:9/unreachable",
    );

    let offline_recs: Value = http
        .get(format!("{base}/api/setup/recommendations?refresh=1"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(offline_recs["ok"], true);
    assert_eq!(offline_recs["offline_fallback"], true);
    assert_eq!(offline_recs["source"], "cached");
    assert_eq!(offline_recs["dataset_version"], "2099.06.01.1");

    let offline_status: Value = http
        .get(format!("{base}/api/setup/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(offline_status["ok"], true);
    assert_eq!(offline_status["dataset_version"], "2099.06.01.1");
    assert_eq!(offline_status["dataset_source"], "cached");

    gw_handle.abort();
    ds_server.abort();
}
