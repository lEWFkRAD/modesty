use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::checkpoints::MAX_COMPLETED_RECORDS;
use crate::memory::set_mode_0600;
use anyhow::{Context, Result};
use chrono::Utc;
use modesty_secrets::SecretRedactor;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{oneshot, watch, Mutex};
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Module 3: Persistent Background Process Manager (`bg_task`)
// ---------------------------------------------------------------------------

const BG_RING_CAPACITY_BYTES: usize = 256 * 1024;
/// How long the output readers get to store the last lines of a task that just ended.
const OUTPUT_SETTLE: Duration = Duration::from_millis(60);
const NOTICE_TAIL_LINES: usize = 6;
const NOTICE_LINE_CHARS: usize = 240;

/// Seconds a `bg_task` `wait` call may block: `timeout_secs`, 300 by default.
pub fn wait_secs(args: &serde_json::Value) -> u64 {
    args.get("timeout_secs")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(300)
        .clamp(1, modesty_effects::MAX_EXEC_TIMEOUT_SECS)
}

/// The last few lines of a task's output, each cut to a readable length.
fn notice_tail(text: &str) -> String {
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(NOTICE_TAIL_LINES)..]
        .iter()
        .map(|l| {
            if l.chars().count() > NOTICE_LINE_CHARS {
                let cut: String = l.chars().take(NOTICE_LINE_CHARS).collect();
                format!("{cut}...")
            } else {
                (*l).to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackgroundTaskInfo {
    pub id: String,
    pub label: String,
    pub command: String,
    pub cwd: String,
    pub status: String,
    pub running: bool,
    pub pid: Option<u32>,
    pub exit_code: Option<i32>,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub elapsed_secs: f64,
    pub log_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackgroundTaskOutput {
    pub id: String,
    pub status: String,
    pub running: bool,
    pub exit_code: Option<i32>,
    pub elapsed_s: f64,
    pub output: String,
    pub log_path: String,
}

struct BgTaskMutable {
    status: String,
    running: bool,
    pid: Option<u32>,
    exit_code: Option<i32>,
    finished_at: Option<String>,
    finished_elapsed_secs: Option<f64>,
    finished_seq: Option<u64>,
    ring: VecDeque<u8>,
    /// The session has been shown how the task ended (or stopped it itself).
    announced: bool,
}

struct BgTaskEntry {
    id: String,
    label: String,
    command: String,
    cwd: String,
    started_at: String,
    started_instant: Instant,
    log_path: PathBuf,
    /// The chat that started the task; it is told when the task ends.
    owner_session: Option<String>,
    /// Set to `true` once the process has ended.
    done_tx: watch::Sender<bool>,
    state: std::sync::Mutex<BgTaskMutable>,
    stdin: Arc<Mutex<Option<tokio::process::ChildStdin>>>,
    kill_tx: std::sync::Mutex<Option<oneshot::Sender<()>>>,
}

impl BgTaskMutable {
    fn running(pid: Option<u32>) -> Self {
        Self {
            status: "running".to_string(),
            running: true,
            pid,
            exit_code: None,
            finished_at: None,
            finished_elapsed_secs: None,
            finished_seq: None,
            ring: VecDeque::with_capacity(4096),
            announced: false,
        }
    }
}

impl Drop for BgTaskEntry {
    fn drop(&mut self) {
        let pid_to_kill = {
            let g = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if g.running {
                g.pid
            } else {
                None
            }
        };
        #[cfg(unix)]
        if let Some(pid) = pid_to_kill {
            modesty_effects::kill_process_tree(pid);
        }
        #[cfg(not(unix))]
        let _ = pid_to_kill;
    }
}

impl BgTaskEntry {
    fn finish(&self, exit_code: Option<i32>, seq: u64) {
        let status = match exit_code {
            Some(0) => "exited",
            _ => "failed",
        };
        self.end(status, exit_code, seq, false);
    }

    /// Whoever stopped it knows, so there is no notice.
    fn finish_killed(&self, seq: u64) {
        self.end("killed", None, seq, true);
    }

    fn end(&self, status: &str, exit_code: Option<i32>, seq: u64, announced: bool) {
        {
            let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
            g.running = false;
            g.status = status.to_string();
            g.exit_code = exit_code;
            g.finished_at = Some(Utc::now().to_rfc3339());
            g.finished_elapsed_secs = Some(self.started_instant.elapsed().as_secs_f64());
            g.finished_seq = Some(seq);
            g.announced |= announced;
        }
        self.done_tx.send_replace(true);
    }

    fn snapshot(&self) -> BackgroundTaskInfo {
        let g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let elapsed_secs = g
            .finished_elapsed_secs
            .unwrap_or_else(|| self.started_instant.elapsed().as_secs_f64());
        BackgroundTaskInfo {
            id: self.id.clone(),
            label: self.label.clone(),
            command: self.command.clone(),
            cwd: self.cwd.clone(),
            status: g.status.clone(),
            running: g.running,
            pid: g.pid,
            exit_code: g.exit_code,
            started_at: self.started_at.clone(),
            finished_at: g.finished_at.clone(),
            elapsed_secs,
            log_path: self.log_path.to_string_lossy().to_string(),
        }
    }

    async fn append_output(&self, chunk: &[u8], redactor: &Arc<std::sync::RwLock<SecretRedactor>>) {
        let raw = String::from_utf8_lossy(chunk);
        let scrubbed = match redactor.read() {
            Ok(r) => r.scrub(&raw),
            Err(poisoned) => poisoned.into_inner().scrub(&raw),
        };
        let bytes = scrubbed.into_bytes();
        {
            let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let overflow = g
                .ring
                .len()
                .saturating_add(bytes.len())
                .saturating_sub(BG_RING_CAPACITY_BYTES);
            if overflow > 0 {
                let to_drop = overflow.min(g.ring.len());
                g.ring.drain(..to_drop);
            }
            if bytes.len() >= BG_RING_CAPACITY_BYTES {
                g.ring.clear();
                g.ring
                    .extend(&bytes[bytes.len() - BG_RING_CAPACITY_BYTES..]);
            } else {
                g.ring.extend(&bytes);
            }
        }
        // Offload log append onto the blocking pool so async executor threads never block on disk I/O.
        let log_path = self.log_path.clone();
        let _ = tokio::task::spawn_blocking(move || {
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&log_path)
            {
                use std::io::Write;
                let _ = f.write_all(&bytes);
            }
        })
        .await;
    }
}

pub struct BackgroundTaskManager {
    tasks_dir: PathBuf,
    tasks: Arc<Mutex<HashMap<String, Arc<BgTaskEntry>>>>,
    seq: Arc<std::sync::atomic::AtomicU64>,
}

impl Drop for BackgroundTaskManager {
    fn drop(&mut self) {
        if let Ok(guard) = self.tasks.try_lock() {
            for entry in guard.values() {
                if let Some(tx) = entry
                    .kill_tx
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take()
                {
                    let _ = tx.send(());
                }
                let pid = {
                    let g = entry.state.lock().unwrap_or_else(|e| e.into_inner());
                    if g.running {
                        g.pid
                    } else {
                        None
                    }
                };
                if let Some(p) = pid {
                    modesty_effects::kill_process_tree(p);
                }
                #[cfg(not(unix))]
                let _ = pid;
            }
        }
    }
}

impl BackgroundTaskManager {
    pub fn new(tasks_dir: PathBuf) -> Self {
        let _ = std::fs::create_dir_all(&tasks_dir);
        Self {
            tasks_dir,
            tasks: Arc::new(Mutex::new(HashMap::new())),
            seq: Arc::new(std::sync::atomic::AtomicU64::new(1)),
        }
    }

    fn evict_completed_locked(map: &mut HashMap<String, Arc<BgTaskEntry>>) {
        let mut completed: Vec<(u64, String)> = map
            .iter()
            .filter_map(|(id, e)| {
                let g = e.state.lock().unwrap_or_else(|err| err.into_inner());
                if !g.running {
                    Some((g.finished_seq.unwrap_or(0), id.clone()))
                } else {
                    None
                }
            })
            .collect();
        if completed.len() <= MAX_COMPLETED_RECORDS {
            return;
        }
        completed.sort_by_key(|(seq, _)| *seq);
        let to_remove = completed.len() - MAX_COMPLETED_RECORDS;
        for (_, id) in completed.into_iter().take(to_remove) {
            map.remove(&id);
        }
    }

    pub async fn spawn_task(
        &self,
        command: &str,
        cwd: &Path,
        label: Option<&str>,
        redactor: Arc<std::sync::RwLock<SecretRedactor>>,
    ) -> Result<BackgroundTaskInfo> {
        self.spawn_task_for(command, cwd, label, redactor, None)
            .await
    }

    /// Like [`Self::spawn_task`]. With an owner, that session gets one notice when the
    /// task ends, through [`Self::take_finished_notices`].
    pub async fn spawn_task_for(
        &self,
        command: &str,
        cwd: &Path,
        label: Option<&str>,
        redactor: Arc<std::sync::RwLock<SecretRedactor>>,
        owner_session: Option<&str>,
    ) -> Result<BackgroundTaskInfo> {
        let id = format!("bg-{}", &Uuid::new_v4().to_string()[..8]);
        let log_path = self.new_log(&id).await;

        let mut cmd = modesty_effects::build_shell_command(command);
        cmd.current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = cmd
            .spawn()
            .with_context(|| format!("failed to spawn background command: {command}"))?;
        let pid = child.id();
        let child_stdin = child.stdin.take();
        let child_stdout = child.stdout.take();
        let child_stderr = child.stderr.take();

        let clean_label = label
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| command.chars().take(60).collect());

        let (kill_tx, kill_rx) = oneshot::channel::<()>();
        let entry = Arc::new(BgTaskEntry {
            id: id.clone(),
            label: clean_label,
            command: command.to_string(),
            cwd: cwd.to_string_lossy().to_string(),
            started_at: Utc::now().to_rfc3339(),
            started_instant: Instant::now(),
            log_path,
            owner_session: owner_session.map(str::to_string),
            done_tx: watch::channel(false).0,
            state: std::sync::Mutex::new(BgTaskMutable::running(pid)),
            stdin: Arc::new(Mutex::new(child_stdin)),
            kill_tx: std::sync::Mutex::new(Some(kill_tx)),
        });

        // Spawn stdout reader
        if let Some(mut out) = child_stdout {
            let e_clone = Arc::clone(&entry);
            let r_clone = Arc::clone(&redactor);
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                while let Ok(n) = out.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    e_clone.append_output(&buf[..n], &r_clone).await;
                }
            });
        }

        // Spawn stderr reader
        if let Some(mut err) = child_stderr {
            let e_clone = Arc::clone(&entry);
            let r_clone = Arc::clone(&redactor);
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                while let Ok(n) = err.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    e_clone.append_output(&buf[..n], &r_clone).await;
                }
            });
        }

        // Spawn lifecycle watcher (holds Child with kill_on_drop(true) until exit or -pgid SIGTERM->SIGKILL)
        let e_watch = Arc::clone(&entry);
        let tasks_watch = Arc::clone(&self.tasks);
        let seq_watch = Arc::clone(&self.seq);
        tokio::spawn(async move {
            tokio::select! {
                wait_res = child.wait() => {
                    let code = wait_res.ok().and_then(|s| s.code());
                    let seq_n = seq_watch.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    e_watch.finish(code, seq_n);
                }
                _ = kill_rx => {
                    let pgid = child.id().or(pid);
                    #[cfg(unix)]
                    if let Some(p) = pgid {
                        modesty_effects::terminate_process_group(p);
                    }
                    #[cfg(not(unix))]
                    let _ = pgid;

                    let exited_gracefully = tokio::time::timeout(
                        Duration::from_millis(750),
                        child.wait(),
                    )
                    .await
                    .is_ok();
                    if !exited_gracefully {
                        if let Some(p) = pgid {
                            modesty_effects::kill_process_tree(p);
                        }
                        let _ = child.kill().await;
                        let _ = child.wait().await;
                    }
                    let seq_n = seq_watch.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    e_watch.finish_killed(seq_n);
                }
            }
            // Drop stdin pipe once process terminates
            *e_watch.stdin.lock().await = None;
            let mut map = tasks_watch.lock().await;
            Self::evict_completed_locked(&mut map);
        });

        let info = entry.snapshot();
        {
            let mut map = self.tasks.lock().await;
            map.insert(id, entry);
            Self::evict_completed_locked(&mut map);
        }
        Ok(info)
    }

    /// Go on with a command that already runs, as a background task of `session_id`. `work` ends
    /// the command when it is aborted.
    pub async fn adopt(
        &self,
        command: &str,
        cwd: &str,
        started: Instant,
        redactor: Arc<std::sync::RwLock<SecretRedactor>>,
        session_id: &str,
        mut work: tokio::task::JoinHandle<modesty_effects::EffectOutcome>,
    ) -> BackgroundTaskInfo {
        let id = format!("bg-{}", &Uuid::new_v4().to_string()[..8]);
        let (kill_tx, kill_rx) = oneshot::channel::<()>();
        let entry = Arc::new(BgTaskEntry {
            log_path: self.new_log(&id).await,
            label: command.chars().take(60).collect(),
            command: command.to_string(),
            cwd: cwd.to_string(),
            started_at: Utc::now().to_rfc3339(),
            started_instant: started,
            owner_session: Some(session_id.to_string()),
            done_tx: watch::channel(false).0,
            state: std::sync::Mutex::new(BgTaskMutable::running(None)),
            stdin: Arc::new(Mutex::new(None)),
            kill_tx: std::sync::Mutex::new(Some(kill_tx)),
            id,
        });
        let info = entry.snapshot();
        self.tasks
            .lock()
            .await
            .insert(info.id.clone(), Arc::clone(&entry));
        let (tasks, seq) = (Arc::clone(&self.tasks), Arc::clone(&self.seq));
        tokio::spawn(async move {
            let ended = tokio::select! {
                ended = &mut work => Some(ended),
                _ = kill_rx => None,
            };
            let seq = seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            match ended {
                Some(Ok(outcome)) => {
                    entry
                        .append_output(outcome.output.as_bytes(), &redactor)
                        .await;
                    entry.finish(outcome.ok.then_some(0), seq);
                }
                Some(Err(_)) => entry.finish(None, seq),
                None => {
                    work.abort();
                    entry.finish_killed(seq);
                }
            }
            Self::evict_completed_locked(&mut *tasks.lock().await);
        });
        info
    }

    /// An empty log for the task `id`, readable only by its owner.
    async fn new_log(&self, id: &str) -> PathBuf {
        let log_path = self.tasks_dir.join(format!("{id}.log"));
        let (dir, path) = (self.tasks_dir.clone(), log_path.clone());
        let _ = tokio::task::spawn_blocking(move || {
            let _ = std::fs::create_dir_all(&dir);
            let _ = std::fs::write(&path, b"");
            set_mode_0600(&path);
        })
        .await;
        log_path
    }

    pub async fn list_tasks(&self) -> Vec<BackgroundTaskInfo> {
        let guard = self.tasks.lock().await;
        let mut items: Vec<BackgroundTaskInfo> = guard.values().map(|e| e.snapshot()).collect();
        items.sort_by(|a, b| b.started_at.cmp(&a.started_at));
        items
    }

    pub async fn read_output(&self, id: &str, tail_lines: usize) -> Result<BackgroundTaskOutput> {
        let entry = self
            .tasks
            .lock()
            .await
            .get(id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("background task not found: {id}"))?;
        let info = entry.snapshot();
        let raw_text = {
            let mut g = entry.state.lock().unwrap_or_else(|e| e.into_inner());
            if !g.running {
                g.announced = true;
            }
            let bytes: Vec<u8> = g.ring.iter().copied().collect();
            String::from_utf8_lossy(&bytes).into_owned()
        };
        let tail = tail_lines.clamp(1, 2000);
        let lines: Vec<&str> = raw_text.lines().collect();
        let output = if lines.len() > tail {
            lines[lines.len() - tail..].join("\n")
        } else {
            raw_text
        };
        Ok(BackgroundTaskOutput {
            id: info.id,
            status: info.status,
            running: info.running,
            exit_code: info.exit_code,
            elapsed_s: info.elapsed_secs,
            output,
            log_path: info.log_path,
        })
    }

    /// Waits until the task ends or `timeout` passes, then returns its newest output.
    /// Returns at once for a task that has already ended.
    pub async fn wait_task(
        &self,
        id: &str,
        timeout: Duration,
        tail_lines: usize,
    ) -> Result<BackgroundTaskOutput> {
        let entry = self
            .tasks
            .lock()
            .await
            .get(id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("background task not found: {id}"))?;
        let mut done = entry.done_tx.subscribe();
        if tokio::time::timeout(timeout, done.wait_for(|d| *d))
            .await
            .is_ok()
        {
            // The readers get the last lines just after the process ends.
            tokio::time::sleep(OUTPUT_SETTLE).await;
        }
        drop(entry);
        self.read_output(id, tail_lines).await
    }

    /// One note for every task of `session_id` that has ended and has not been shown to
    /// the session yet. Each task is reported once.
    pub async fn take_finished_notices(&self, session_id: &str) -> Option<String> {
        let ended: Vec<Arc<BgTaskEntry>> = {
            let guard = self.tasks.lock().await;
            guard
                .values()
                .filter(|e| e.owner_session.as_deref() == Some(session_id))
                .filter(|e| {
                    let mut g = e.state.lock().unwrap_or_else(|err| err.into_inner());
                    let fresh = !g.running && !g.announced;
                    if fresh {
                        g.announced = true;
                    }
                    fresh
                })
                .cloned()
                .collect()
        };
        if ended.is_empty() {
            return None;
        }
        tokio::time::sleep(OUTPUT_SETTLE).await;
        let mut note = String::new();
        for entry in ended {
            let info = entry.snapshot();
            let tail = {
                let g = entry.state.lock().unwrap_or_else(|e| e.into_inner());
                let bytes: Vec<u8> = g.ring.iter().copied().collect();
                notice_tail(&String::from_utf8_lossy(&bytes))
            };
            let exit = info
                .exit_code
                .map_or_else(|| "no exit code".to_string(), |c| format!("exit code {c}"));
            note.push_str(&format!(
                "\n\n[Background task {} ({}) finished: {exit} after {:.0}s. Log: {}]",
                info.id, info.label, info.elapsed_secs, info.log_path
            ));
            if !tail.is_empty() {
                note.push_str(&format!("\n[Its last lines]\n{tail}"));
            }
        }
        Some(note)
    }

    pub async fn send_input(&self, id: &str, input: &str) -> Result<String> {
        let entry = self
            .tasks
            .lock()
            .await
            .get(id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("background task not found: {id}"))?;
        let mut stdin_guard = entry.stdin.lock().await;
        let stdin = stdin_guard
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("stdin is closed for task {id}"))?;
        stdin.write_all(input.as_bytes()).await?;
        stdin.flush().await?;
        Ok(format!("Sent {} bytes to task {id}.", input.len()))
    }

    pub async fn kill_task(&self, id: &str) -> Result<BackgroundTaskInfo> {
        let entry = self
            .tasks
            .lock()
            .await
            .get(id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("background task not found: {id}"))?;
        let tx = entry
            .kill_tx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(tx) = tx {
            let _ = tx.send(());
            // Give the watcher a brief moment to complete -pgid SIGTERM/SIGKILL and update state
            for _ in 0..25 {
                if !entry.snapshot().running {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
        }
        Ok(entry.snapshot())
    }
}
