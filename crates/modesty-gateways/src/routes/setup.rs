//! MOD-871: Guided first-run setup HTTP/SSE endpoints.
//!
//! Routes:
//! - `GET  /api/setup/status`
//! - `GET  /api/setup/hardware`
//! - `GET  /api/setup/recommendations?refresh=0|1`
//! - `POST /api/setup/install`
//! - `GET  /api/setup/progress/{job_id}` (JSON snapshot or SSE stream)
//! - `POST /api/setup/complete`

use std::collections::HashMap;
use std::convert::Infallible;
use std::path::Path as FsPath;
use std::sync::Arc;
use std::time::Duration;

use axum::{
    extract::{Path, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse,
    },
    Json,
};
use chrono::Utc;
use modesty_core::{
    collect_hardware_profile, default_barbatos_config_dir, evaluate_hardware_recommendations,
    is_first_run_needed, launch_spec_for_pack, list_installed_packs, load_first_run_state,
    load_recommendations, maybe_refresh_recommendations, save_first_run_state,
    update_config_toml_for_pack, write_active_barbatos_profile, EngineKind, EngineSupervisor,
    FirstRunState, InstallStage, ModestyRuntime,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::{broadcast, RwLock};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetupInstallResult {
    pub pack_id: String,
    pub pack_path: String,
    pub sha256: String,
    pub served_model_id: String,
    pub base_url: String,
    pub active_profile_path: Option<String>,
    pub engine_launched: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetupJobStatus {
    pub job_id: String,
    pub pack_id: String,
    pub stage: String,
    pub received_bytes: u64,
    pub total_bytes: u64,
    pub progress_pct: u8,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<SetupInstallResult>,
    pub done: bool,
}

struct SetupJobEntry {
    snapshot: RwLock<SetupJobStatus>,
    events_tx: broadcast::Sender<SetupJobStatus>,
}

pub struct SetupManager {
    pub engine: Arc<EngineSupervisor>,
    jobs: RwLock<HashMap<String, Arc<SetupJobEntry>>>,
}

impl Default for SetupManager {
    fn default() -> Self {
        Self::new()
    }
}

impl SetupManager {
    pub fn new() -> Self {
        Self {
            engine: Arc::new(EngineSupervisor::new()),
            jobs: RwLock::new(HashMap::new()),
        }
    }

    async fn insert_job(&self, initial: SetupJobStatus) -> Arc<SetupJobEntry> {
        let (events_tx, _) = broadcast::channel(64);
        let entry = Arc::new(SetupJobEntry {
            snapshot: RwLock::new(initial.clone()),
            events_tx,
        });
        let mut map = self.jobs.write().await;
        if map.len() >= 32 {
            let mut completed_keys = Vec::new();
            for (k, v) in map.iter() {
                if v.snapshot.read().await.done {
                    completed_keys.push(k.clone());
                }
            }
            for k in completed_keys {
                map.remove(&k);
            }
        }
        map.insert(initial.job_id, Arc::clone(&entry));
        entry
    }

    async fn get_job(&self, job_id: &str) -> Option<Arc<SetupJobEntry>> {
        self.jobs.read().await.get(job_id).cloned()
    }
}

async fn update_job(entry: &SetupJobEntry, next: SetupJobStatus) {
    *entry.snapshot.write().await = next.clone();
    let _ = entry.events_tx.send(next);
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct RecommendationsQuery {
    #[serde(default)]
    refresh: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct ProgressQuery {
    #[serde(default)]
    stream: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct SetupInstallRequest {
    pack_id: String,
    #[serde(default)]
    port: Option<u16>,
    #[serde(default)]
    launch_engine: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct SetupCompleteRequest {
    #[serde(default)]
    pack_id: Option<String>,
}

pub(crate) async fn api_setup_status(
    State(rt): State<Arc<ModestyRuntime>>,
    State(setup): State<Arc<SetupManager>>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let data_dir = rt.data_dir_path();
    let packs_dir = rt.config.resolved_packs_dir();
    let outcome = load_recommendations(&data_dir)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
    let installed_packs = list_installed_packs(&packs_dir, &outcome.dataset);
    let first_run_needed = is_first_run_needed(&data_dir, &packs_dir, &outcome.dataset);
    let first_run_state = load_first_run_state(&data_dir);
    let active_model = rt.model_to_show().await;
    let base_url = rt.active_base_url();
    let engine = setup.engine.status().await;

    Ok(Json(json!({
        "ok": true,
        "first_run_needed": first_run_needed,
        "installed_packs": installed_packs,
        "active_model": active_model,
        "active_pack_id": first_run_state.as_ref().and_then(|s| s.installed_pack_id.clone()),
        "base_url": base_url,
        "packs_dir": packs_dir.to_string_lossy(),
        "engine_running": engine.running,
        "engine": engine,
        "dataset_version": outcome.dataset.dataset_version,
        "dataset_source": outcome.source,
        "offline_fallback": outcome.offline_fallback,
        "first_run_state": first_run_state,
    })))
}

pub(crate) async fn api_setup_hardware(
    State(rt): State<Arc<ModestyRuntime>>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let packs_dir = rt.config.resolved_packs_dir();
    let hardware = collect_hardware_profile(&packs_dir)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
    Ok(Json(json!({
        "ok": true,
        "hardware": hardware,
    })))
}

pub(crate) async fn api_setup_recommendations(
    State(rt): State<Arc<ModestyRuntime>>,
    Query(q): Query<RecommendationsQuery>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let data_dir = rt.data_dir_path();
    let packs_dir = rt.config.resolved_packs_dir();
    let force_refresh = matches!(
        q.refresh
            .as_deref()
            .map(str::trim)
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("1" | "true" | "yes")
    );

    let recs_url = rt.config.resolved_recommendations_url();
    let outcome = maybe_refresh_recommendations(&data_dir, Some(&recs_url), force_refresh)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
    let hardware = collect_hardware_profile(&packs_dir)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
    let report = evaluate_hardware_recommendations(&hardware, &outcome.dataset);
    let installed_packs = list_installed_packs(&packs_dir, &outcome.dataset);

    Ok(Json(json!({
        "ok": true,
        "dataset_version": report.dataset_version,
        "hf_repo": report.hf_repo,
        "source": outcome.source,
        "refreshed": outcome.refreshed,
        "skipped_metered": outcome.skipped_metered,
        "offline_fallback": outcome.offline_fallback,
        "matched_tier": report.matched_tier,
        "packs": report.packs,
        "no_fit_message": report.no_fit_message,
        "installed_packs": installed_packs,
        "hardware": hardware,
    })))
}

pub(crate) async fn api_setup_install(
    State(rt): State<Arc<ModestyRuntime>>,
    State(setup): State<Arc<SetupManager>>,
    Json(req): Json<SetupInstallRequest>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let pack_id = req.pack_id.trim().to_string();
    if pack_id.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "pack_id is required".to_string()));
    }

    let data_dir = rt.data_dir_path();
    let packs_dir = rt.config.resolved_packs_dir();
    let outcome = load_recommendations(&data_dir)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
    let Some(pack) = outcome
        .dataset
        .packs
        .iter()
        .find(|p| p.pack_id == pack_id)
        .cloned()
    else {
        return Err((
            StatusCode::BAD_REQUEST,
            format!("unknown pack_id '{pack_id}'"),
        ));
    };

    let skip_engine_env = std::env::var("MODESTY_SETUP_SKIP_ENGINE")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"));
    let launch_engine = req.launch_engine.unwrap_or(!skip_engine_env);

    let job_id = Uuid::new_v4().simple().to_string();
    let pack_id_resp = pack.pack_id.clone();
    let initial = SetupJobStatus {
        job_id: job_id.clone(),
        pack_id: pack.pack_id.clone(),
        stage: "queued".to_string(),
        received_bytes: 0,
        total_bytes: pack.download_bytes(),
        progress_pct: 0,
        message: format!("Queued installation for {}...", pack.display_name),
        error: None,
        result: None,
        done: false,
    };
    let entry = setup.insert_job(initial).await;
    let setup_cl = Arc::clone(&setup);
    let rt_cl = Arc::clone(&rt);
    let hf_repo = outcome.dataset.hf_repo.clone();
    let dataset = outcome.dataset.clone();
    let requested_port = req.port;

    tokio::spawn(async move {
        let res = run_setup_install_job(SetupInstallJobCtx {
            rt: &rt_cl,
            setup: &setup_cl,
            entry: &entry,
            data_dir: &data_dir,
            packs_dir: &packs_dir,
            hf_repo: &hf_repo,
            dataset: &dataset,
            pack: &pack,
            requested_port,
            launch_engine,
        })
        .await;

        if let Err(err) = res {
            let prev = entry.snapshot.read().await.clone();
            update_job(
                &entry,
                SetupJobStatus {
                    job_id: prev.job_id,
                    pack_id: prev.pack_id,
                    stage: "error".to_string(),
                    received_bytes: prev.received_bytes,
                    total_bytes: prev.total_bytes,
                    progress_pct: prev.progress_pct,
                    message: format!("Setup failed: {err:#}"),
                    error: Some(format!("{err:#}")),
                    result: None,
                    done: true,
                },
            )
            .await;
        }
    });

    Ok(Json(json!({
        "ok": true,
        "job_id": job_id,
        "pack_id": pack_id_resp,
    })))
}

struct SetupInstallJobCtx<'a> {
    rt: &'a ModestyRuntime,
    setup: &'a SetupManager,
    entry: &'a Arc<SetupJobEntry>,
    data_dir: &'a FsPath,
    packs_dir: &'a FsPath,
    hf_repo: &'a str,
    dataset: &'a modesty_core::RecommendationDataset,
    pack: &'a modesty_core::RecommendationPack,
    requested_port: Option<u16>,
    launch_engine: bool,
}

async fn run_setup_install_job(ctx: SetupInstallJobCtx<'_>) -> anyhow::Result<()> {
    let SetupInstallJobCtx {
        rt,
        setup,
        entry,
        data_dir,
        packs_dir,
        hf_repo,
        dataset,
        pack,
        requested_port,
        launch_engine,
    } = ctx;
    let hardware = collect_hardware_profile(packs_dir).await?;
    let report = evaluate_hardware_recommendations(&hardware, dataset);

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<modesty_core::InstallProgress>();
    let entry_cl = Arc::clone(entry);
    let forwarder = tokio::spawn(async move {
        while let Some(prog) = rx.recv().await {
            let stage = match prog.stage {
                InstallStage::CheckingDisk => "checking_disk",
                InstallStage::ResolvingDigest => "resolving_digest",
                InstallStage::Downloading => "downloading",
                InstallStage::Verifying => "verifying",
                InstallStage::Installing => "installing",
                InstallStage::Ready => "installing",
            };
            let pct = prog
                .received_bytes
                .saturating_mul(85)
                .checked_div(prog.total_bytes)
                .map(|v| v.min(85) as u8)
                .unwrap_or(10);
            let prev = entry_cl.snapshot.read().await.clone();
            update_job(
                &entry_cl,
                SetupJobStatus {
                    job_id: prev.job_id,
                    pack_id: prev.pack_id,
                    stage: stage.to_string(),
                    received_bytes: prog.received_bytes,
                    total_bytes: prog.total_bytes,
                    progress_pct: pct,
                    message: prog.message,
                    error: None,
                    result: None,
                    done: false,
                },
            )
            .await;
        }
    });

    let installed = modesty_core::install_pack_and_engine(
        hf_repo,
        pack,
        &hardware,
        data_dir,
        packs_dir,
        |prog| {
            let _ = tx.send(prog);
        },
    )
    .await;
    drop(tx);
    let _ = forwarder.await;
    let installed = installed?;

    let active_profile_path = match pack.engine {
        EngineKind::Barbatos => Some(write_active_barbatos_profile(
            &default_barbatos_config_dir(),
            &hardware,
            report.matched_tier.as_ref(),
            pack,
            &installed.sha256,
        )?),
        EngineKind::LlamaCpp => None,
    };

    let (base_url, engine_launched, managed_engine) = if launch_engine {
        let prev = entry.snapshot.read().await.clone();
        update_job(
            entry,
            SetupJobStatus {
                job_id: prev.job_id,
                pack_id: prev.pack_id,
                stage: "launching_engine".to_string(),
                received_bytes: installed.size_bytes,
                total_bytes: installed.size_bytes,
                progress_pct: 92,
                message: format!(
                    "Starting {}. This can take a few minutes...",
                    pack.display_name
                ),
                error: None,
                result: None,
                done: false,
            },
        )
        .await;

        let spec = launch_spec_for_pack(
            pack,
            &installed,
            active_profile_path.clone(),
            requested_port,
        );
        let launched = setup
            .engine
            .launch_and_activate(spec, data_dir, &rt.vault, Some(rt))
            .await?;
        (launched.base_url, true, launched.managed)
    } else {
        let base_url = rt.active_base_url();
        update_config_toml_for_pack(data_dir, &base_url, &pack.served_model_id)?;
        rt.reload_basalt_endpoint(&base_url, Some(&pack.served_model_id))
            .await;
        (base_url, false, None)
    };

    let state = FirstRunState {
        completed: true,
        installed_pack_id: Some(pack.pack_id.clone()),
        installed_pack_path: Some(installed.path.to_string_lossy().into_owned()),
        active_model: Some(pack.served_model_id.clone()),
        updated_at: Utc::now().to_rfc3339(),
        managed_engine,
    };
    save_first_run_state(data_dir, &state)?;

    let prev = entry.snapshot.read().await.clone();
    update_job(
        entry,
        SetupJobStatus {
            job_id: prev.job_id,
            pack_id: prev.pack_id,
            stage: "ready".to_string(),
            received_bytes: installed.size_bytes,
            total_bytes: installed.size_bytes,
            progress_pct: 100,
            message: format!("{} is installed and ready.", pack.display_name),
            error: None,
            result: Some(SetupInstallResult {
                pack_id: pack.pack_id.clone(),
                pack_path: installed.path.to_string_lossy().into_owned(),
                sha256: installed.sha256,
                served_model_id: pack.served_model_id.clone(),
                base_url,
                active_profile_path: active_profile_path
                    .map(|path| path.to_string_lossy().into_owned()),
                engine_launched,
            }),
            done: true,
        },
    )
    .await;

    Ok(())
}

pub(crate) async fn api_setup_progress(
    State(setup): State<Arc<SetupManager>>,
    Path(job_id): Path<String>,
    headers: HeaderMap,
    Query(q): Query<ProgressQuery>,
) -> axum::response::Response {
    let Some(entry) = setup.get_job(&job_id).await else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": format!("unknown setup job '{job_id}'") })),
        )
            .into_response();
    };

    let wants_sse = headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.to_ascii_lowercase().contains("text/event-stream"))
        || matches!(
            q.stream.as_deref().map(str::trim),
            Some("1" | "true" | "yes")
        );

    if !wants_sse {
        let snap = entry.snapshot.read().await.clone();
        return (StatusCode::OK, Json(json!({ "ok": true, "job": snap }))).into_response();
    }

    let initial = entry.snapshot.read().await.clone();
    let rx = entry.events_tx.subscribe();
    let stream = async_stream_from_setup_job(initial, rx);
    let sse = Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("keepalive"),
    );
    (crate::sse_response_headers(), sse).into_response()
}

fn async_stream_from_setup_job(
    initial: SetupJobStatus,
    rx: broadcast::Receiver<SetupJobStatus>,
) -> impl futures_util::Stream<Item = Result<Event, Infallible>> {
    futures_util::stream::unfold(
        (Some(initial), rx, false),
        |(pending_initial, mut rx, finished)| async move {
            if finished {
                return None;
            }
            if let Some(snap) = pending_initial {
                let done = snap.done;
                let data = serde_json::to_string(&snap).unwrap_or_else(|_| "{}".to_string());
                let ev = Event::default().event("progress").data(data);
                return Some((Ok(ev), (None, rx, done)));
            }
            match rx.recv().await {
                Ok(snap) => {
                    let done = snap.done;
                    let data = serde_json::to_string(&snap).unwrap_or_else(|_| "{}".to_string());
                    let ev = Event::default().event("progress").data(data);
                    Some((Ok(ev), (None, rx, done)))
                }
                Err(broadcast::error::RecvError::Lagged(_)) => None,
                Err(broadcast::error::RecvError::Closed) => None,
            }
        },
    )
}

pub(crate) async fn api_setup_complete(
    State(state): State<crate::AppState>,
    Json(req): Json<Option<SetupCompleteRequest>>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let rt = &state.runtime;
    let data_dir = rt.data_dir_path();
    let mut state_doc = load_first_run_state(&data_dir).unwrap_or_default();
    state_doc.completed = true;
    if let Some(pid) = req
        .and_then(|r| r.pack_id)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        state_doc.installed_pack_id = Some(pid);
    }
    if state_doc.active_model.is_none() {
        state_doc.active_model = Some(rt.active_model().await);
    }
    state_doc.updated_at = Utc::now().to_rfc3339();
    save_first_run_state(&data_dir, &state_doc)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;

    let pairing = crate::web::pairing_offer(&state).map(|offer| {
        json!({
            "mode": offer.mode,
            "url": offer.url,
            "name": offer.name,
            "payload": offer.payload,
            "relay_url": offer.relay_url,
            "peer_id": offer.peer_id,
        })
    });

    Ok(Json(json!({
        "ok": true,
        "first_run_state": state_doc,
        "pairing_available": pairing.is_some(),
        "pairing": pairing,
    })))
}

#[cfg(test)]
mod tests {
    use modesty_core::{ModestyConfig, ModestyRuntime};
    use modesty_secrets::SecretVault;
    use serde_json::Value;

    #[tokio::test]
    async fn setup_routes_status_hardware_recommendations_and_install_with_mock_hf() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let packs_dir = tmp.path().join("packs");
        let barbatos_cfg = tmp.path().join("barbatos-cfg");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&packs_dir).unwrap();

        let payload = b"BASALTMF-MOCK-QWEN4C".to_vec();
        let valid_sha = modesty_core::sha256_bytes(&payload);

        let hf_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let hf_addr = hf_listener.local_addr().unwrap();
        let hf_server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = hf_listener.accept().await else {
                    break;
                };
                let body = payload.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let _ = sock.read(&mut buf).await;
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = sock.write_all(hdr.as_bytes()).await;
                    let _ = sock.write_all(&body).await;
                });
            }
        });

        let mut ds: modesty_core::RecommendationDataset = serde_json::from_str(include_str!(
            "../../../modesty-core/testdata/barbatos-recommendations.json"
        ))
        .unwrap();
        ds.dataset_version = "2099.12.21.1".to_string();
        let compact = ds
            .packs
            .iter_mut()
            .find(|p| p.pack_id == "qwen4-35b-a3b-compact-nvfp4")
            .unwrap();
        compact.sha256 = valid_sha;
        compact.size_bytes = 20;
        std::fs::write(
            data_dir.join("model-recommendations.json"),
            serde_json::to_string_pretty(&ds).unwrap(),
        )
        .unwrap();

        std::env::set_var(modesty_core::ENV_HF_BASE_URL, format!("http://{hf_addr}"));
        std::env::set_var(modesty_core::ENV_ALLOW_LOCAL_HF, "1");
        std::env::set_var(
            modesty_core::ENV_BARBATOS_CONFIG_DIR,
            barbatos_cfg.to_string_lossy().as_ref(),
        );

        let cfg = ModestyConfig {
            data_dir: data_dir.to_string_lossy().into_owned(),
            packs_dir: Some(packs_dir.to_string_lossy().into_owned()),
            ..ModestyConfig::default()
        };
        let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
        let app = crate::build_router(rt);

        let gw_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gw_addr = gw_listener.local_addr().unwrap();
        let gw_task = tokio::spawn(async move {
            let _ = axum::serve(gw_listener, app).await;
        });
        let base = format!("http://{gw_addr}");
        let http = reqwest::Client::new();

        // 1. Status initially reports first_run_needed = true.
        let status_json: Value = http
            .get(format!("{base}/api/setup/status"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(status_json["first_run_needed"], true);

        // 2. Hardware probe endpoint responds cleanly.
        let hw_json: Value = http
            .get(format!("{base}/api/setup/hardware"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(hw_json["ok"], true);
        assert!(hw_json["hardware"]["ram"]["total_mib"].as_u64().unwrap() > 0);

        // 3. Recommendations returns non-empty packs from dataset.
        let rec_json: Value = http
            .get(format!("{base}/api/setup/recommendations?refresh=0"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let packs = rec_json["packs"].as_array().unwrap();
        assert!(packs.len() >= 2);
        // The message appears exactly when this machine fits no pack.
        let any_fit = packs.iter().any(|p| p["compatible"] == true);
        assert_eq!(rec_json["no_fit_message"].is_string(), !any_fit);

        // 4. Unknown pack returns 400.
        let bad_resp = http
            .post(format!("{base}/api/setup/install"))
            .json(&serde_json::json!({ "pack_id": "nonexistent-pack" }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_resp.status(), reqwest::StatusCode::BAD_REQUEST);

        // 5. Install the compact pack against mock HF (with launch_engine=false) and poll progress.
        let inst_json: Value = http
            .post(format!("{base}/api/setup/install"))
            .json(&serde_json::json!({
                "pack_id": "qwen4-35b-a3b-compact-nvfp4",
                "launch_engine": false
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let job_id = inst_json["job_id"].as_str().unwrap().to_string();

        let mut final_job = Value::Null;
        for _ in 0..40 {
            let p_json: Value = http
                .get(format!("{base}/api/setup/progress/{job_id}"))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            if p_json["job"]["done"] == true {
                final_job = p_json["job"].clone();
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(final_job["stage"], "ready", "job={final_job}");
        assert!(packs_dir
            .join("Qwen4-35B-A3B-Compact-NVFP4.basalt")
            .is_file());
        assert!(barbatos_cfg.join("active-profile.json").is_file());

        // 6. Status now reports first_run_needed = false and Complete endpoint succeeds.
        let status_after: Value = http
            .get(format!("{base}/api/setup/status"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(status_after["first_run_needed"], false);

        let comp_json: Value = http
            .post(format!("{base}/api/setup/complete"))
            .json(&serde_json::json!({ "pack_id": "qwen4-35b-a3b-compact-nvfp4" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(comp_json["first_run_state"]["completed"], true);

        std::env::remove_var(modesty_core::ENV_HF_BASE_URL);
        std::env::remove_var(modesty_core::ENV_ALLOW_LOCAL_HF);
        std::env::remove_var(modesty_core::ENV_BARBATOS_CONFIG_DIR);
        gw_task.abort();
        hf_server.abort();
    }
}
