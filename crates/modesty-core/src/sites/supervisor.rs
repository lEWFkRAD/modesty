use std::collections::VecDeque;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, RwLock as StdRwLock};
use std::time::{Duration, Instant};

use anyhow::Result;
use chrono::Utc;
use modesty_effects::EffectPolicy;
use modesty_secrets::SecretRedactor;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::{oneshot, RwLock};
use tokio::task::JoinHandle;

use super::types::{SiteProcessState, SiteProcessStatus};
use super::validation::check_command_allowed;
use super::{TailscaleSitesManager, MAX_LOG_RING_LINES};

// ---------------------------------------------------------------------------
// Process Supervision State
// ---------------------------------------------------------------------------

pub(super) struct SupervisedProcess {
    pub(super) status: Arc<RwLock<SiteProcessStatus>>,
    pub(super) logs: Arc<RwLock<VecDeque<String>>>,
    pub(super) log_path: PathBuf,
    pub(super) stop_tx: Option<oneshot::Sender<()>>,
    pub(super) task: JoinHandle<()>,
}

impl TailscaleSitesManager {
    pub(super) async fn start_supervisor(
        &self,
        slug: &str,
        command: &str,
        cwd: &Path,
        policy: &EffectPolicy,
    ) -> Result<()> {
        check_command_allowed(policy, command)?;
        self.stop_supervisor(slug).await;
        std::fs::create_dir_all(&self.logs_root)?;
        let log_path = self.logs_root.join(format!("{slug}.log"));
        let status = Arc::new(RwLock::new(SiteProcessStatus {
            state: SiteProcessState::Starting,
            pid: None,
            restarts: 0,
            started_at: Some(Utc::now().to_rfc3339()),
            last_exit_code: None,
            last_error: None,
        }));
        let logs = Arc::new(RwLock::new(VecDeque::with_capacity(MAX_LOG_RING_LINES)));
        let (stop_tx, mut stop_rx) = oneshot::channel::<()>();

        let cmd_owned = command.to_string();
        let cwd_owned = cwd.to_path_buf();
        let status_bg = Arc::clone(&status);
        let logs_bg = Arc::clone(&logs);
        let log_path_bg = log_path.clone();
        let redactor_bg = Arc::clone(&self.redactor);
        let slug_bg = slug.to_string();

        let task = tokio::spawn(async move {
            let mut crash_times: VecDeque<Instant> = VecDeque::new();
            let mut restarts: u32 = 0;

            loop {
                let mut cmd = modesty_effects::build_shell_command(&cmd_owned);
                cmd.current_dir(&cwd_owned)
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .kill_on_drop(true);
                let spawned = cmd.spawn();
                let mut child = match spawned {
                    Ok(c) => c,
                    Err(e) => {
                        let msg = format!("failed to spawn command: {e}");
                        append_site_log(&logs_bg, &log_path_bg, &redactor_bg, &msg).await;
                        let mut st = status_bg.write().await;
                        st.state = SiteProcessState::Crashed;
                        st.pid = None;
                        st.last_error = Some(msg);
                        break;
                    }
                };
                let pid = child.id();
                {
                    let mut st = status_bg.write().await;
                    st.state = SiteProcessState::Running;
                    st.pid = pid;
                    st.restarts = restarts;
                    st.started_at = Some(Utc::now().to_rfc3339());
                    st.last_error = None;
                }
                append_site_log(
                    &logs_bg,
                    &log_path_bg,
                    &redactor_bg,
                    &format!("[modesty-site:{slug_bg}] started pid={}", pid.unwrap_or(0)),
                )
                .await;

                if let Some(stdout) = child.stdout.take() {
                    let l = Arc::clone(&logs_bg);
                    let p = log_path_bg.clone();
                    let r = Arc::clone(&redactor_bg);
                    tokio::spawn(async move {
                        let mut lines = BufReader::new(stdout).lines();
                        while let Ok(Some(line)) = lines.next_line().await {
                            append_site_log(&l, &p, &r, &line).await;
                        }
                    });
                }
                if let Some(stderr) = child.stderr.take() {
                    let l = Arc::clone(&logs_bg);
                    let p = log_path_bg.clone();
                    let r = Arc::clone(&redactor_bg);
                    tokio::spawn(async move {
                        let mut lines = BufReader::new(stderr).lines();
                        while let Ok(Some(line)) = lines.next_line().await {
                            append_site_log(&l, &p, &r, &line).await;
                        }
                    });
                }

                let stopped_by_user = tokio::select! {
                    res = child.wait() => {
                        let code = res.ok().and_then(|s| s.code());
                        let mut st = status_bg.write().await;
                        st.pid = None;
                        st.last_exit_code = code;
                        drop(st);
                        append_site_log(
                            &logs_bg,
                            &log_path_bg,
                            &redactor_bg,
                            &format!("[modesty-site:{slug_bg}] exited code={code:?}"),
                        ).await;
                        false
                    }
                    _ = &mut stop_rx => {
                        let pgid = child.id().or(pid);
                        #[cfg(unix)]
                        if let Some(p) = pgid {
                            modesty_effects::terminate_process_group(p);
                        }
                        #[cfg(not(unix))]
                        let _ = pgid;
                        if tokio::time::timeout(Duration::from_millis(750), child.wait()).await.is_err() {
                            if let Some(p) = pgid {
                                modesty_effects::kill_process_tree(p);
                            }
                            let _ = child.kill().await;
                            let _ = child.wait().await;
                        }
                        let mut st = status_bg.write().await;
                        st.state = SiteProcessState::Stopped;
                        st.pid = None;
                        drop(st);
                        append_site_log(
                            &logs_bg,
                            &log_path_bg,
                            &redactor_bg,
                            &format!("[modesty-site:{slug_bg}] stopped"),
                        ).await;
                        true
                    }
                };

                if stopped_by_user {
                    break;
                }

                // Unexpected exit: bounded exponential backoff (max 5 crashes within 60s)
                let now_inst = Instant::now();
                crash_times.push_back(now_inst);
                while crash_times
                    .front()
                    .is_some_and(|t| now_inst.duration_since(*t) > Duration::from_secs(60))
                {
                    crash_times.pop_front();
                }
                if crash_times.len() > 5 {
                    let msg = "process crashed >5 times in 60s; supervisor halted".to_string();
                    append_site_log(&logs_bg, &log_path_bg, &redactor_bg, &msg).await;
                    let mut st = status_bg.write().await;
                    st.state = SiteProcessState::Crashed;
                    st.last_error = Some(msg);
                    break;
                }
                restarts = restarts.saturating_add(1);
                let backoff_secs = (1u64 << restarts.min(4)).clamp(2, 30);
                {
                    let mut st = status_bg.write().await;
                    st.state = SiteProcessState::Restarting;
                    st.restarts = restarts;
                    st.last_error = Some(format!(
                        "exited unexpectedly; restarting in {backoff_secs}s"
                    ));
                }
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {}
                    _ = &mut stop_rx => {
                        let mut st = status_bg.write().await;
                        st.state = SiteProcessState::Stopped;
                        st.pid = None;
                        break;
                    }
                }
            }
        });

        // Give the spawned task a brief tick to populate Running/PID
        tokio::time::sleep(Duration::from_millis(40)).await;

        let mut sups = self.supervisors.lock().await;
        sups.insert(
            slug.to_string(),
            SupervisedProcess {
                status,
                logs,
                log_path,
                stop_tx: Some(stop_tx),
                task,
            },
        );
        Ok(())
    }

    pub(super) async fn stop_supervisor(&self, slug: &str) {
        let removed = {
            let mut sups = self.supervisors.lock().await;
            sups.remove(slug)
        };
        if let Some(mut sup) = removed {
            if let Some(tx) = sup.stop_tx.take() {
                let _ = tx.send(());
            }
            let _ = tokio::time::timeout(Duration::from_secs(2), sup.task).await;
        }
    }
}

async fn append_site_log(
    ring: &Arc<RwLock<VecDeque<String>>>,
    log_path: &Path,
    redactor: &Arc<StdRwLock<SecretRedactor>>,
    raw_line: &str,
) {
    let scrubbed = {
        let rg = redactor.read().unwrap_or_else(|e| e.into_inner());
        rg.scrub(raw_line)
    };
    let stamped = format!("{} {}", Utc::now().format("%H:%M:%S"), scrubbed);
    {
        let mut g = ring.write().await;
        while g.len() >= MAX_LOG_RING_LINES {
            g.pop_front();
        }
        g.push_back(stamped.clone());
    }
    if let Ok(mut f) = tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)
        .await
    {
        use tokio::io::AsyncWriteExt;
        let _ = f.write_all(format!("{stamped}\n").as_bytes()).await;
    }
}

pub(super) async fn wait_for_local_port(port: u16, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    while Instant::now() < deadline {
        if tokio::net::TcpStream::connect(addr).await.is_ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(120)).await;
    }
}
