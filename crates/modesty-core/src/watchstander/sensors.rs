use std::path::PathBuf;

use chrono::{Duration, Utc};

use modesty_effects::sha256_hex;

use crate::config::ModestyConfig;
use crate::orders::OrdersFile;
use crate::runtime::ModestyRuntime;
use crate::scopes::ScopesFile;
use crate::store::NewOpenLoop;

use super::{inspect_git_repo_dirty, SensorFinding};

impl ModestyRuntime {
    /// Zero-LLM deterministic Rust sensors checking jobs, approvals, unfinished todos,
    /// dirty git repos, inbox drops, RSI correction patterns, health, and opted-in goal state.
    pub async fn run_deterministic_sensors(
        &self,
        orders: &OrdersFile,
        skip_backend_probe: bool,
    ) -> Vec<SensorFinding> {
        let _ = self.sync_deterministic_open_loops().await;
        let mut findings = Vec::new();
        let now = Utc::now();

        // 1. Jobs sensor: parked / failed / needs-attention durable jobs.
        if let Ok(all_jobs) = crate::jobs::list_jobs(&self.jobs) {
            for j in all_jobs {
                let is_problem = matches!(
                    j.status,
                    crate::jobs::JobStatus::NeedsAttention
                        | crate::jobs::JobStatus::BudgetParked
                        | crate::jobs::JobStatus::Failed
                        | crate::jobs::JobStatus::Blocked
                );
                if is_problem {
                    let sev = if matches!(
                        j.status,
                        crate::jobs::JobStatus::Failed | crate::jobs::JobStatus::NeedsAttention
                    ) {
                        "warn"
                    } else {
                        "info"
                    };
                    let basis = format!("jobs|{}|{:?}", j.job_id, j.status);
                    findings.push(SensorFinding {
                        sensor: "jobs".to_string(),
                        scope: if j.plan.scope.trim().is_empty() {
                            "default".to_string()
                        } else {
                            j.plan.scope.clone()
                        },
                        title: format!("Durable job {:?}: {}", j.status, j.plan.goal),
                        summary: format!(
                            "Job `{}` paused with status {:?} ({} steps done, {} loop passes).",
                            j.job_id, j.status, j.steps_done, j.loop_passes_used
                        ),
                        proof: format!("jobs.db status={:?} last_seq={}", j.status, j.last_seq),
                        severity: sev.to_string(),
                        untrusted_origin: false,
                        issue_hash: sha256_hex(basis.as_bytes())[..16].to_string(),
                        repo_path: None,
                    });
                }
            }
        }

        // 2. Approvals sensor: pending approvals waiting > 30 minutes.
        for p in self.effects.list_pending() {
            let age_mins = chrono::DateTime::parse_from_rfc3339(&p.created_at)
                .map(|dt| (now - dt.with_timezone(&Utc)).num_minutes())
                .unwrap_or(0);
            if age_mins >= 30 {
                let basis = format!("approvals|{}", p.id);
                findings.push(SensorFinding {
                    sensor: "approvals".to_string(),
                    scope: "default".to_string(),
                    title: format!("Pending approval waiting {}m: {}", age_mins, p.summary),
                    summary: format!(
                        "Approval `{}` ({:?} risk) in session `{}` awaits owner sign-off.",
                        p.id, p.risk, p.session_id
                    ),
                    proof: format!("created_at={} age_mins={}", p.created_at, age_mins),
                    severity: "warn".to_string(),
                    untrusted_origin: false,
                    issue_hash: sha256_hex(basis.as_bytes())[..16].to_string(),
                    repo_path: None,
                });
            }
        }

        // 3. Todos sensor: unfinished session_todos left idle >= 2 hours (synced into open_loops).
        if let Ok(idle_todos) = self.sessions.list_idle_unfinished_todos(2, 10).await {
            let owner = self.owner_first_name();
            let mut active_todo_keys = Vec::new();
            for item in idle_todos {
                let dk = format!("todos:{}", item.session_id);
                active_todo_keys.push(dk.clone());
                let preview = item
                    .pending_items
                    .iter()
                    .take(3)
                    .map(|t| t.content.as_str())
                    .collect::<Vec<_>>()
                    .join("; ");
                let _ = self
                    .sessions
                    .upsert_open_loop(NewOpenLoop {
                        dedupe_key: Some(dk),
                        owner: owner.clone(),
                        scope: Some(item.scope.clone()),
                        kind: "follow_up".to_string(),
                        title: format!(
                            "{} unfinished todo(s) in '{}'",
                            item.pending_items.len(),
                            item.session_title
                        ),
                        detail: self.scrub(&preview),
                        source_session_id: Some(item.session_id.clone()),
                        priority: Some("normal".to_string()),
                        due_at: None,
                        stale_after: Some((now + Duration::days(7)).to_rfc3339()),
                    })
                    .await;
                findings.push(SensorFinding {
                    sensor: "todos".to_string(),
                    scope: item.scope,
                    title: format!(
                        "{} unfinished todo(s) in idle session '{}'",
                        item.pending_items.len(),
                        item.session_title
                    ),
                    summary: self.scrub(&preview),
                    proof: format!(
                        "session_id={} updated_at={}",
                        item.session_id, item.updated_at
                    ),
                    severity: "info".to_string(),
                    untrusted_origin: false,
                    issue_hash: sha256_hex(format!("todos|{}", item.session_id).as_bytes())[..16]
                        .to_string(),
                    repo_path: None,
                });
            }
        }

        // 4. Repo sensor: check cwd & `code` scope roots for uncommitted drift (zero LLM).
        let mut candidate_repos: Vec<PathBuf> = Vec::new();
        let cwd_path = ModestyConfig::expand_path(&self.config.cwd);
        if cwd_path.join(".git").exists() {
            candidate_repos.push(cwd_path);
        }
        let scopes = ScopesFile::load_or_default(&self.data_dir_path());
        if let Some(code_sc) = scopes.get("code") {
            for r in &code_sc.allowed_roots {
                let p = ModestyConfig::expand_path(r);
                if p.join(".git").exists() && !candidate_repos.iter().any(|x| x == &p) {
                    candidate_repos.push(p);
                }
            }
        }
        for repo in candidate_repos.into_iter().take(6) {
            if let Some((dirty_count, preview)) = inspect_git_repo_dirty(&repo) {
                let name = repo
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| repo.display().to_string());
                let basis = format!("repo|{}|{dirty_count}", repo.display());
                findings.push(SensorFinding {
                    sensor: "repo".to_string(),
                    scope: "code".to_string(),
                    title: format!("Repo '{name}' has {dirty_count} uncommitted change(s)"),
                    summary: format!("git status --porcelain: {preview}"),
                    proof: format!("repo={} dirty_files={dirty_count}", repo.display()),
                    severity: "info".to_string(),
                    untrusted_origin: false,
                    issue_hash: sha256_hex(basis.as_bytes())[..16].to_string(),
                    repo_path: Some(repo.to_string_lossy().to_string()),
                });
            }
        }

        // 5. Inbox sensor: dropped files in `<data_dir>/inbox/` (ALWAYS untrusted_origin = true!).
        let inbox_dir = self.data_dir_path().join("inbox");
        if let Ok(entries) = std::fs::read_dir(&inbox_dir) {
            let mut files: Vec<String> = entries
                .flatten()
                .filter_map(|e| {
                    let p = e.path();
                    if !p.is_file() {
                        return None;
                    }
                    let name = p.file_name()?.to_string_lossy().to_string();
                    if name.eq_ignore_ascii_case("readme.md") || name.starts_with('.') {
                        return None;
                    }
                    Some(name)
                })
                .collect();
            files.sort();
            if !files.is_empty() {
                let preview = files.iter().take(5).cloned().collect::<Vec<_>>().join(", ");
                let basis = format!("inbox|{}", files.join("|"));
                findings.push(SensorFinding {
                    sensor: "inbox".to_string(),
                    scope: "default".to_string(),
                    title: format!("{} inbox drop(s) awaiting triage", files.len()),
                    summary: format!("Files in inbox/: {preview}"),
                    proof: format!("inbox_dir={} count={}", inbox_dir.display(), files.len()),
                    severity: "info".to_string(),
                    untrusted_origin: true,
                    issue_hash: sha256_hex(basis.as_bytes())[..16].to_string(),
                    repo_path: None,
                });
            }
        }

        // 6. RSI Correction-to-Orders distillation (zero LLM, never mutates ORDERS.md).
        let distilled = self.distill_rsi_order_proposals();
        if distilled > 0 {
            findings.push(SensorFinding {
                sensor: "rsi".to_string(),
                scope: "code".to_string(),
                title: format!(
                    "Staged {distilled} General Orders refinement proposal(s) from RSI corrections"
                ),
                summary: "Review proposed 1-line ORDERS.md updates on Morning Desk.".to_string(),
                proof: format!("distilled_proposals={distilled}"),
                severity: "info".to_string(),
                untrusted_origin: false,
                issue_hash: sha256_hex(format!("rsi-distill|{distilled}").as_bytes())[..16]
                    .to_string(),
                repo_path: None,
            });
        }

        // 7. Health sensor: check backend reachability if enabled.
        if !skip_backend_probe {
            let st = self.basalt.fetch_status().await;
            if !st.reachable {
                let basis = format!("health|backend_down|{}", self.config.base_url);
                findings.push(SensorFinding {
                    sensor: "health".to_string(),
                    scope: "fleet".to_string(),
                    title: "Inference backend unreachable".to_string(),
                    summary: format!(
                        "Configured backend `{}` did not respond to `/status`.",
                        self.config.base_url
                    ),
                    proof: format!("base_url={} reachable=false", self.config.base_url),
                    severity: "critical".to_string(),
                    untrusted_origin: false,
                    issue_hash: sha256_hex(basis.as_bytes())[..16].to_string(),
                    repo_path: None,
                });
            }
        }

        // 8. Goal sensor: only surfaces if `/goal watch on` or `allow_idle_goal_watch = true`.
        if let Some(g) = self.load_goal() {
            if g.status == "active" && (g.watch_enabled || orders.defaults.allow_idle_goal_watch) {
                let basis = format!("goal|{}", g.text);
                findings.push(SensorFinding {
                    sensor: "goal".to_string(),
                    scope: "default".to_string(),
                    title: format!("Opted-in goal watch active: {}", g.text),
                    summary: "Standing goal is opted into Tier 0/1 idle watchstanding.".to_string(),
                    proof: format!(
                        "watch_enabled={} log_entries={}",
                        g.watch_enabled,
                        g.log.len()
                    ),
                    severity: "info".to_string(),
                    untrusted_origin: false,
                    issue_hash: sha256_hex(basis.as_bytes())[..16].to_string(),
                    repo_path: None,
                });
            }
        }

        findings
    }
}
