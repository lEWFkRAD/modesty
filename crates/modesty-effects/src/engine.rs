//! EffectEngine: policy evaluation, approval queue, guarded execution, and audit logging.

use crate::audit::{AuditLog, AuditRecord, AuditVerifyReport};
use crate::command_rules::BlockedCommand;
use crate::delete_card;
use crate::diff::{apply_unified_diff, write_file_atomic};
use crate::folder_deletes::protected_path;
use crate::hooks::{HookEngine, HookEvent, HookResult};
use crate::kept::{refused_folders, taken_from, Kept};
use crate::policy::{
    EffectDecision, EffectOutcome, EffectPolicy, EffectRequest, PendingApproval,
    DEFAULT_EXEC_TIMEOUT_SECS, MAX_EXEC_TIMEOUT_SECS,
};
use crate::shell::{build_shell_command, kill_process_tree};
use crate::slow_hint::{rg_on_path, slow_command_hint};
use crate::web::{
    format_search_results, is_retryable_searxng_error, normalize_recency, search_searxng,
    shared_web_search_semaphore, web_fetch, web_search_cascade, SearchApiKeys,
    SEARXNG_RETRY_BACKOFF_MS,
};
use crate::web_cache::{WebCache, WEB_CACHE_TTL_SECS};
use anyhow::{anyhow, Context, Result};
use chrono::Utc;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedSender;
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Effect engine
// ---------------------------------------------------------------------------

/// A periodic liveness signal emitted while a tool effect is executing.
/// Carries the last ~200 chars of live output so the UI can show real progress.
/// The caller (core layer) pairs this with the tool name when translating to a
/// `StreamEvent`, so the effects crate does not need to know the tool name.
#[derive(Debug, Clone)]
pub struct EffectHeartbeat {
    /// Milliseconds since the effect started.
    pub elapsed_ms: u64,
    /// The last ~200 bytes of live output (sanitized by the caller).
    pub output_tail: String,
}

/// Live output kept for heartbeats while a command runs.
const LIVE_OUTPUT_BYTES: usize = 512;
const HEARTBEAT_TAIL_BYTES: usize = 200;

/// The newest output as text, starting on a character boundary.
fn live_output_tail(bytes: &[u8]) -> String {
    let start = bytes.len().saturating_sub(HEARTBEAT_TAIL_BYTES);
    let tail = &bytes[start..];
    // A UTF-8 character has at most three continuation bytes.
    let cut = if start == 0 {
        0
    } else {
        tail.iter()
            .take(3)
            .take_while(|b| (**b & 0xC0) == 0x80)
            .count()
    };
    String::from_utf8_lossy(&tail[cut..]).into_owned()
}

/// How long a finished command waits for its output pipes to close. Helpers that the
/// shell does not wait for, such as `> >(tee log)`, write their last lines in this time.
/// Only a command that leaves a process holding the pipes waits for all of it.
const PIPE_CLOSE_GRACE: Duration = Duration::from_secs(2);

/// Starts the note in the result of a command that left a process running.
pub const STILL_RUNNING_NOTE: &str = "[Still running in the background:";

/// Aborts the heartbeat task on every exit path: completion, timeout or cancellation.
struct HeartbeatGuard(tokio::task::JoinHandle<()>);

impl Drop for HeartbeatGuard {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn derive_data_dir(backup_root: &Option<PathBuf>) -> Option<PathBuf> {
    let p = backup_root.as_ref()?;
    if p.file_name().and_then(|n| n.to_str()) == Some("backups") {
        p.parent().map(|pp| pp.to_path_buf())
    } else {
        Some(p.clone())
    }
}

const MAX_PENDING_APPROVALS: usize = 64;

pub struct EffectEngine {
    policy: RwLock<EffectPolicy>,
    audit: Arc<AuditLog>,
    redactor: Arc<RwLock<modesty_secrets::SecretRedactor>>,
    backup_root: Option<PathBuf>,
    pending: Mutex<Vec<PendingApproval>>,
    /// Per chat, the folders whose deletion was refused since the user last wrote.
    kept: Mutex<HashMap<String, Vec<Kept>>>,
    search_keys: RwLock<SearchApiKeys>,
    web_off: AtomicBool,
    web_cache: Arc<WebCache>,
    hooks: HookEngine,
}

impl EffectEngine {
    pub fn new(
        policy: EffectPolicy,
        audit: Arc<AuditLog>,
        redactor: Arc<RwLock<modesty_secrets::SecretRedactor>>,
        backup_root: Option<PathBuf>,
    ) -> Self {
        let data_dir = derive_data_dir(&backup_root);
        let web_cache = Arc::new(
            data_dir
                .as_ref()
                .and_then(|d| {
                    let _ = fs::create_dir_all(d);
                    WebCache::open(d.join("web_cache.db")).ok()
                })
                .unwrap_or_else(|| WebCache::in_memory().expect("in-memory web cache")),
        );
        let hooks = HookEngine::new(data_dir);
        Self {
            policy: RwLock::new(policy),
            audit,
            redactor,
            backup_root,
            pending: Mutex::new(Vec::new()),
            kept: Mutex::default(),
            search_keys: RwLock::new(SearchApiKeys::default()),
            web_off: AtomicBool::new(false),
            web_cache,
            hooks,
        }
    }

    /// Whether Modesty may search the web and read pages at all. The user's switch: it holds for
    /// every chat, whatever a scope or the policy allows.
    pub fn web_enabled(&self) -> bool {
        !self.web_off.load(Ordering::Relaxed)
    }

    fn web_or_off(&self) -> Result<()> {
        if self.web_enabled() {
            return Ok(());
        }
        Err(anyhow!(
            "The user has turned the web off for Modesty (Settings, Abilities). Answer without it, or ask them to turn it on."
        ))
    }

    pub fn set_web_enabled(&self, on: bool) {
        self.web_off.store(!on, Ordering::Relaxed);
    }

    pub fn set_search_keys(&self, keys: SearchApiKeys) {
        *self.search_keys.write().unwrap_or_else(|e| e.into_inner()) = keys;
    }

    pub fn search_keys(&self) -> SearchApiKeys {
        self.search_keys
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn web_cache(&self) -> &WebCache {
        &self.web_cache
    }

    pub fn set_hooks_repo_dir(&self, repo_dir: Option<PathBuf>) {
        self.hooks.set_repo_dir(repo_dir);
    }

    pub fn hook_engine(&self) -> &HookEngine {
        &self.hooks
    }

    pub fn policy(&self) -> EffectPolicy {
        self.policy
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn set_policy(&self, policy: EffectPolicy) {
        *self.policy.write().unwrap_or_else(|e| e.into_inner()) = policy;
    }

    /// See [`EffectPolicy::set_auto_approve`].
    pub fn set_auto_approve(&self, enabled: bool) {
        self.policy
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .set_auto_approve(enabled);
    }

    pub fn is_auto_approve(&self) -> bool {
        self.policy
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .is_auto_approve()
    }

    pub fn evaluate(&self, req: &EffectRequest) -> EffectDecision {
        self.policy
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .evaluate(req)
    }

    /// [`Self::evaluate`] for a chat: what the user just refused to delete is refused again,
    /// also when it is tried another way and without another question.
    pub fn decide(&self, session_id: &str, req: &EffectRequest) -> EffectDecision {
        if self.kept_folder(session_id, req).is_some() {
            return EffectDecision::Deny;
        }
        self.evaluate(req)
    }

    /// The user wrote something, which can make a refused delete right again.
    pub fn lift_refusals(&self, session_id: &str) {
        self.kept
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(session_id);
    }

    /// The refused folder that `req` would take something from.
    fn kept_folder(&self, session_id: &str, req: &EffectRequest) -> Option<String> {
        let kept = self
            .kept
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(session_id)
            .cloned()?;
        taken_from(req, &kept).map(|k| k.folder.clone())
    }

    /// Remember the folders of a delete that the user or a deny rule refused. A command that
    /// only has to be asked about elsewhere is not refused yet.
    fn remember_refusal(&self, session_id: &str, req: &EffectRequest, reason: &str) {
        let EffectRequest::ExecCommand { command, cwd, .. } = req else {
            return;
        };
        let by_rule = || {
            is_policy_denial(reason)
                && self
                    .policy()
                    .blocked_command(command, cwd.as_deref())
                    .is_some()
        };
        if reason != DENIED_BY_USER && !by_rule() {
            return;
        }
        let refused = refused_folders(req);
        if refused.is_empty() {
            return;
        }
        let mut all = self.kept.lock().unwrap_or_else(|e| e.into_inner());
        let kept = all.entry(session_id.to_string()).or_default();
        for one in refused {
            if !kept.contains(&one) {
                kept.push(one);
            }
        }
    }

    pub fn queue_approval(&self, session_id: &str, req: EffectRequest) -> PendingApproval {
        self.queue_approval_for_tool(session_id, req, None, None)
    }

    pub fn queue_approval_for_tool(
        &self,
        session_id: &str,
        req: EffectRequest,
        tool_call_id: Option<String>,
        tool_name: Option<String>,
    ) -> PendingApproval {
        let p = PendingApproval {
            id: Uuid::new_v4().to_string(),
            created_at: Utc::now().to_rfc3339(),
            session_id: session_id.to_string(),
            summary: req.summary(),
            risk: req.risk_tier(),
            request: req,
            tool_call_id,
            tool_name,
            delete: None,
        };
        self.push_pending(p)
    }

    /// Queue `req` for approval. For a command that deletes folders the question names them,
    /// which takes a look at the disk.
    pub async fn ask_approval(
        &self,
        session_id: &str,
        req: EffectRequest,
        tool_call_id: Option<String>,
        tool_name: Option<String>,
    ) -> PendingApproval {
        let mut card = None;
        if let EffectRequest::ExecCommand { command, cwd, .. } = &req {
            let folders = self.policy().ask_first_folders(command, cwd.as_deref());
            if !folders.is_empty() {
                let look = tokio::task::spawn_blocking(move || delete_card::describe(&folders));
                // A network drive that hangs must not hold up the question.
                let looked = tokio::time::timeout(LOOK_FOR, look).await;
                card = looked.ok().and_then(Result::ok);
            }
        }
        let summary = match (&card, &req) {
            (Some(card), EffectRequest::ExecCommand { command, .. }) => card.text(command),
            _ => req.summary(),
        };
        self.push_pending(PendingApproval {
            id: Uuid::new_v4().to_string(),
            created_at: Utc::now().to_rfc3339(),
            session_id: session_id.to_string(),
            summary,
            risk: req.risk_tier(),
            request: req,
            tool_call_id,
            tool_name,
            delete: card,
        })
    }

    fn push_pending(&self, p: PendingApproval) -> PendingApproval {
        let mut g = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        // Asked again without an answer: only the newest question counts.
        g.retain(|old| !p.replaces(old));
        while g.len() >= MAX_PENDING_APPROVALS {
            g.remove(0);
        }
        g.push(p.clone());
        p
    }

    pub fn has_pending_for_session(&self, session_id: &str) -> bool {
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|p| p.session_id == session_id)
    }

    pub fn list_pending(&self) -> Vec<PendingApproval> {
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn pending_count(&self) -> usize {
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn take_pending(&self, id: &str) -> Option<PendingApproval> {
        let mut g = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        g.iter().position(|p| p.id == id).map(|pos| g.remove(pos))
    }

    fn redact(&self, s: &str) -> String {
        self.redactor
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .scrub(s)
    }

    fn finish_audit_result(
        id: String,
        session_id: &str,
        kind: &str,
        custom: bool,
        err: Option<String>,
    ) -> String {
        match err {
            Some(err) => {
                if custom {
                    tracing::error!(
                        audit_id = %id,
                        session_id,
                        kind = %kind,
                        "custom audit write failed; returning error-marked audit_id: {err}"
                    );
                } else {
                    tracing::error!(
                        audit_id = %id,
                        session_id,
                        kind = %kind,
                        "audit write failed; returning error-marked audit_id: {err}"
                    );
                }
                format!("audit-error:{id}")
            }
            None => id,
        }
    }

    fn audit_redacted(
        &self,
        session_id: &str,
        req: &EffectRequest,
        decision: &str,
        ok: bool,
        redacted_output: &str,
    ) -> String {
        let id = Uuid::new_v4().to_string();
        let preview: String = redacted_output.chars().take(500).collect();
        let kind = req.kind_name().to_string();
        let rec = AuditRecord {
            id: id.clone(),
            ts: Utc::now().to_rfc3339(),
            session_id: session_id.to_string(),
            kind: kind.clone(),
            summary: self.redact(&req.summary()),
            decision: decision.to_string(),
            ok,
            output_preview: preview,
            prev_hash: String::new(),
            entry_hash: String::new(),
        };
        let err = self.audit.record(&rec).err().map(|e| format!("{e:#}"));
        Self::finish_audit_result(id, session_id, &kind, false, err)
    }

    /// Async audit path: run the fsync'd (`synchronous=FULL`) SQLite insert on Tokio's
    /// blocking pool so it never stalls the async runtime reactor. Error behavior matches
    /// [`Self::audit_redacted`]: log at ERROR and return `audit-error:<id>`.
    async fn audit_redacted_async(
        &self,
        session_id: &str,
        req: &EffectRequest,
        decision: &str,
        ok: bool,
        redacted_output: &str,
    ) -> String {
        let id = Uuid::new_v4().to_string();
        let preview: String = redacted_output.chars().take(500).collect();
        let kind = req.kind_name().to_string();
        let rec = AuditRecord {
            id: id.clone(),
            ts: Utc::now().to_rfc3339(),
            session_id: session_id.to_string(),
            kind: kind.clone(),
            summary: self.redact(&req.summary()),
            decision: decision.to_string(),
            ok,
            output_preview: preview,
            prev_hash: String::new(),
            entry_hash: String::new(),
        };
        let audit = Arc::clone(&self.audit);
        let err = match tokio::task::spawn_blocking(move || audit.record(&rec)).await {
            Ok(Ok(())) => None,
            Ok(Err(e)) => Some(format!("{e:#}")),
            Err(e) => Some(format!("audit write blocking task join failed: {e}")),
        };
        Self::finish_audit_result(id, session_id, &kind, false, err)
    }

    pub fn record_custom_audit(
        &self,
        session_id: &str,
        kind: &str,
        summary: &str,
        decision: &str,
        ok: bool,
        output: &str,
    ) -> String {
        let id = Uuid::new_v4().to_string();
        let scrubbed_summary = self.redact(summary);
        let scrubbed_out = self.redact(output);
        let preview: String = scrubbed_out.chars().take(500).collect();
        let rec = AuditRecord {
            id: id.clone(),
            ts: Utc::now().to_rfc3339(),
            session_id: session_id.to_string(),
            kind: kind.to_string(),
            summary: scrubbed_summary,
            decision: decision.to_string(),
            ok,
            output_preview: preview,
            prev_hash: String::new(),
            entry_hash: String::new(),
        };
        let err = self.audit.record(&rec).err().map(|e| format!("{e:#}"));
        Self::finish_audit_result(id, session_id, kind, true, err)
    }

    /// Async variant of [`Self::record_custom_audit`] that offloads the fsync'd SQLite write
    /// to Tokio's blocking pool while preserving `tracing::error!` + `audit-error:<id>`.
    pub async fn record_custom_audit_async(
        &self,
        session_id: &str,
        kind: &str,
        summary: &str,
        decision: &str,
        ok: bool,
        output: &str,
    ) -> String {
        let id = Uuid::new_v4().to_string();
        let scrubbed_summary = self.redact(summary);
        let scrubbed_out = self.redact(output);
        let preview: String = scrubbed_out.chars().take(500).collect();
        let rec = AuditRecord {
            id: id.clone(),
            ts: Utc::now().to_rfc3339(),
            session_id: session_id.to_string(),
            kind: kind.to_string(),
            summary: scrubbed_summary,
            decision: decision.to_string(),
            ok,
            output_preview: preview,
            prev_hash: String::new(),
            entry_hash: String::new(),
        };
        let audit = Arc::clone(&self.audit);
        let err = match tokio::task::spawn_blocking(move || audit.record(&rec)).await {
            Ok(Ok(())) => None,
            Ok(Err(e)) => Some(format!("{e:#}")),
            Err(e) => Some(format!("custom audit write blocking task join failed: {e}")),
        };
        Self::finish_audit_result(id, session_id, kind, true, err)
    }

    /// Public, keyless web search routed strictly through the configured local SearXNG
    /// instance. Never falls back to owner Brave/Tavily/Exa API keys or external scrapers.
    /// Designed for isolated guest/public Q&A sessions (e.g., non-owner Discord users).
    pub async fn web_search_searxng_only(
        &self,
        session_id: &str,
        query: &str,
        count: u32,
        domain: Option<&str>,
        recency: Option<&str>,
    ) -> EffectOutcome {
        let q: String = query.trim().chars().take(300).collect();
        let q = q.trim();
        if q.is_empty() {
            let aid = self
                .record_custom_audit_async(
                    session_id,
                    "public_qa_web_search",
                    "web_search(empty)",
                    "denied",
                    false,
                    "query must not be empty",
                )
                .await;
            return EffectOutcome {
                ok: false,
                status: "error".to_string(),
                output: "web_search failed: query must not be empty".to_string(),
                audit_id: aid,
            };
        }
        let n = count.clamp(1, 5) as usize;
        let norm_dom = domain.map(str::trim).filter(|d| !d.is_empty());
        let norm_rec = normalize_recency(recency);
        let summary = format!(
            "public web_search(searxng-only): {}",
            q.chars().take(120).collect::<String>()
        );

        let sx_url = {
            let keys = self.search_keys.read().unwrap_or_else(|e| e.into_inner());
            keys.effective_searxng_url()
        };
        let Some(sx_url) = sx_url else {
            let msg = "Public web search is unavailable (local SearXNG is disabled).";
            let aid = self
                .record_custom_audit_async(
                    session_id,
                    "public_qa_web_search",
                    &summary,
                    "error",
                    false,
                    msg,
                )
                .await;
            return EffectOutcome {
                ok: false,
                status: "error".to_string(),
                output: msg.to_string(),
                audit_id: aid,
            };
        };

        let cache_key = format!(
            "searxng_public:v1:{}:{}:{}:{}",
            q.to_ascii_lowercase(),
            n,
            norm_dom.unwrap_or("").to_ascii_lowercase(),
            norm_rec.unwrap_or("")
        );
        if let Some(cached) = self.web_cache.get(&cache_key, WEB_CACHE_TTL_SECS) {
            let scrubbed = self.redact(&cached);
            let aid = self
                .record_custom_audit_async(
                    session_id,
                    "public_qa_web_search",
                    &summary,
                    "allowed",
                    true,
                    "cache hit",
                )
                .await;
            return EffectOutcome {
                ok: true,
                status: "ok".to_string(),
                output: scrubbed,
                audit_id: aid,
            };
        }

        let _permit = match shared_web_search_semaphore().acquire().await {
            Ok(p) => p,
            Err(_) => {
                let msg = "Public web search limiter closed.";
                let aid = self
                    .record_custom_audit_async(
                        session_id,
                        "public_qa_web_search",
                        &summary,
                        "error",
                        false,
                        msg,
                    )
                    .await;
                return EffectOutcome {
                    ok: false,
                    status: "error".to_string(),
                    output: msg.to_string(),
                    audit_id: aid,
                };
            }
        };

        let mut last_err: Option<String> = None;
        for attempt in 0..2 {
            match search_searxng(&sx_url, q, n, norm_dom, norm_rec).await {
                Ok(hits) if !hits.is_empty() => {
                    let formatted = format_search_results(q, "SearXNG", &hits);
                    let _ = self.web_cache.put(&cache_key, "search", &formatted);
                    let scrubbed = self.redact(&formatted);
                    let aid = self
                        .record_custom_audit_async(
                            session_id,
                            "public_qa_web_search",
                            &summary,
                            "allowed",
                            true,
                            &format!("{} hit(s)", hits.len()),
                        )
                        .await;
                    return EffectOutcome {
                        ok: true,
                        status: "ok".to_string(),
                        output: scrubbed,
                        audit_id: aid,
                    };
                }
                Ok(_) => {
                    last_err = Some("SearXNG returned 0 results".to_string());
                }
                Err(e) => {
                    let retryable = is_retryable_searxng_error(&e);
                    last_err = Some(format!("SearXNG error: {e}"));
                    if !retryable {
                        break;
                    }
                }
            }
            if attempt == 0 {
                tokio::time::sleep(Duration::from_millis(SEARXNG_RETRY_BACKOFF_MS)).await;
            }
        }

        let err_msg = last_err.unwrap_or_else(|| "SearXNG returned no results".to_string());
        let scrubbed_err = self.redact(&err_msg);
        let aid = self
            .record_custom_audit_async(
                session_id,
                "public_qa_web_search",
                &summary,
                "error",
                false,
                &scrubbed_err,
            )
            .await;
        EffectOutcome {
            ok: false,
            status: "error".to_string(),
            output: format!("Public web search returned no results ({scrubbed_err})."),
            audit_id: aid,
        }
    }

    pub fn record_external_audit(
        &self,
        session_id: &str,
        kind: &str,
        summary: &str,
        decision: &str,
        ok: bool,
        output: &str,
    ) -> String {
        self.record_custom_audit(session_id, kind, summary, decision, ok, output)
    }

    /// Async variant of [`Self::record_external_audit`] that offloads the audit write to
    /// Tokio's blocking pool.
    pub async fn record_external_audit_async(
        &self,
        session_id: &str,
        kind: &str,
        summary: &str,
        decision: &str,
        ok: bool,
        output: &str,
    ) -> String {
        self.record_custom_audit_async(session_id, kind, summary, decision, ok, output)
            .await
    }

    pub async fn web_search_ex(
        &self,
        query: &str,
        count: u32,
        domain: Option<&str>,
        recency: Option<&str>,
    ) -> Result<String> {
        self.web_or_off()?;
        let keys = self.search_keys();
        web_search_cascade(query, count, domain, recency, &keys, &self.web_cache).await
    }

    pub async fn run_hooks(
        &self,
        event: HookEvent,
        session_id: &str,
        tool_name: &str,
        target_path: Option<&str>,
        scope: Option<&str>,
        payload: serde_json::Value,
    ) -> HookResult {
        let allowed_workspaces = self
            .policy
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .allowed_workspaces
            .clone();
        let (result, audit_entries) = self
            .hooks
            .execute(
                event,
                tool_name,
                target_path,
                scope,
                &payload,
                &allowed_workspaces,
            )
            .await;
        for entry in audit_entries {
            self.record_external_audit_async(
                session_id,
                &entry.kind,
                &entry.summary,
                &entry.decision,
                entry.ok,
                &entry.output,
            )
            .await;
        }
        result
    }

    pub async fn execute(
        &self,
        session_id: &str,
        req: &EffectRequest,
        decision_label: &str,
        heartbeat_tx: Option<UnboundedSender<EffectHeartbeat>>,
    ) -> EffectOutcome {
        // What the user approved just now is what they want, whatever they refused before.
        let decision = if decision_label == "approved" {
            self.evaluate(req)
        } else {
            self.decide(session_id, req)
        };
        if decision == EffectDecision::Deny {
            return self
                .record_denied_async(session_id, req, "denied by hard-deny policy")
                .await;
        }
        let result = self.run_effect(session_id, req, heartbeat_tx).await;
        let (ok, output) = match result {
            Ok(out) => (true, out),
            Err(e) => (false, e.to_string()),
        };
        let scrubbed = self.redact(&output);
        let audit_id = self
            .audit_redacted_async(session_id, req, decision_label, ok, &scrubbed)
            .await;
        EffectOutcome {
            ok,
            status: if ok {
                "ok".to_string()
            } else {
                "error".to_string()
            },
            output: scrubbed,
            audit_id,
        }
    }

    async fn run_effect(
        &self,
        session_id: &str,
        req: &EffectRequest,
        heartbeat_tx: Option<UnboundedSender<EffectHeartbeat>>,
    ) -> Result<String> {
        match req {
            EffectRequest::ApplyVerifiedDiff { repo_dir, diff, .. } => {
                let backup = self
                    .backup_root
                    .as_ref()
                    .map(|b| b.join(Uuid::new_v4().to_string()));
                let repo_dir_owned = PathBuf::from(repo_dir);
                let diff_owned = diff.clone();
                let files = tokio::task::spawn_blocking(move || {
                    apply_unified_diff(&repo_dir_owned, &diff_owned, backup.as_deref())
                })
                .await
                .map_err(|e| anyhow!("diff worker join failed: {e}"))??;
                Ok(format!(
                    "applied {} file(s): {}",
                    files.len(),
                    files.join(", ")
                ))
            }
            EffectRequest::WriteFile { path, content } => {
                let p = PathBuf::from(path);
                let path_label = path.clone();
                let bytes = content.as_bytes().to_vec();
                tokio::task::spawn_blocking(move || -> Result<()> {
                    if let Some(parent) = p.parent() {
                        if !parent.as_os_str().is_empty() {
                            fs::create_dir_all(parent).map_err(|e| {
                                annotate_fs_permission_err(e, "create directory for", &path_label)
                            })?;
                        }
                    }
                    write_file_atomic(&p, &bytes)
                        .map_err(|e| annotate_fs_permission_err(e, "write", &path_label))?;
                    Ok(())
                })
                .await
                .map_err(|e| anyhow!("write worker join failed: {e}"))??;
                Ok(format!("wrote {}", path))
            }
            EffectRequest::EditFile {
                path,
                old_str,
                new_str,
                replace_all,
            } => {
                if old_str.is_empty() {
                    let p = PathBuf::from(path);
                    let empty_or_missing = fs::metadata(&p).map(|m| m.len() == 0).unwrap_or(true);
                    if empty_or_missing {
                        return Err(anyhow!(
                            "old_str must not be empty; '{}' is missing or empty, so use write_file instead of edit_file",
                            path
                        ));
                    }
                    return Err(anyhow!(
                        "old_str must not be empty; call read_file first and pass exact verbatim lines to replace"
                    ));
                }
                let p = PathBuf::from(path);
                let old_owned = old_str.clone();
                let new_owned = new_str.clone();
                let path_label = path.clone();
                let replace_all_flag = *replace_all;
                struct EditFileStats {
                    matches: usize,
                    start_line: usize,
                    end_line: usize,
                    extra_lines: Vec<usize>,
                    all_lines: Vec<usize>,
                }
                let stats = tokio::task::spawn_blocking(move || -> Result<EditFileStats> {
                    let text = fs::read_to_string(&p)
                        .map_err(|e| annotate_fs_permission_err(e, "read", &path_label))?;
                    let match_offsets: Vec<usize> =
                        text.match_indices(&old_owned).map(|(off, _)| off).collect();
                    let matches = match_offsets.len();
                    if matches == 0 {
                        return Err(anyhow!(
                            "{}",
                            diagnose_edit_mismatch(&text, &old_owned, &path_label)
                        ));
                    }
                    let first_off = match_offsets[0];
                    let start_line = text[..first_off].bytes().filter(|&b| b == b'\n').count() + 1;
                    let new_newlines = new_owned.bytes().filter(|&b| b == b'\n').count();
                    let end_line = start_line + new_newlines;
                    let extra_lines: Vec<usize> = match_offsets
                        .iter()
                        .skip(1)
                        .take(5)
                        .map(|&off| text[..off].bytes().filter(|&b| b == b'\n').count() + 1)
                        .collect();
                    let mut all_lines: Vec<usize> = match_offsets
                        .iter()
                        .map(|&off| text[..off].bytes().filter(|&b| b == b'\n').count() + 1)
                        .collect();
                    all_lines.dedup();
                    let updated = if replace_all_flag {
                        text.replace(&old_owned, &new_owned)
                    } else {
                        text.replacen(&old_owned, &new_owned, 1)
                    };
                    write_file_atomic(&p, updated.as_bytes())
                        .map_err(|e| annotate_fs_permission_err(e, "write", &path_label))?;
                    Ok(EditFileStats {
                        matches,
                        start_line,
                        end_line,
                        extra_lines,
                        all_lines,
                    })
                })
                .await
                .map_err(|e| anyhow!("edit worker join failed: {e}"))??;
                let EditFileStats {
                    matches,
                    start_line,
                    end_line,
                    extra_lines,
                    all_lines,
                } = stats;
                let line_span = if start_line == end_line {
                    format!("line {start_line}")
                } else {
                    format!("lines {start_line}-{end_line}")
                };
                if replace_all_flag {
                    if matches == 1 {
                        Ok(format!(
                            "edited {} ({line_span}, replaced all 1 match(es))",
                            path
                        ))
                    } else {
                        let sample: Vec<String> =
                            all_lines.iter().take(5).map(|ln| ln.to_string()).collect();
                        let more = if all_lines.len() > 5 { ", ..." } else { "" };
                        Ok(format!(
                            "edited {} (replaced all {} match(es) at line(s) {}{more})",
                            path,
                            matches,
                            sample.join(", ")
                        ))
                    }
                } else if extra_lines.is_empty() {
                    Ok(format!(
                        "edited {} ({line_span}, replaced 1 of {} match(es))",
                        path, matches
                    ))
                } else {
                    let others: Vec<String> = extra_lines.iter().map(|ln| ln.to_string()).collect();
                    let more = if matches > extra_lines.len() + 1 {
                        ", ..."
                    } else {
                        ""
                    };
                    Ok(format!(
                        "edited {} ({line_span}, replaced 1 of {} match(es); remaining match(es) at line(s) {}{more})",
                        path,
                        matches,
                        others.join(", ")
                    ))
                }
            }
            EffectRequest::ExecCommand {
                command,
                cwd,
                timeout_secs,
            } => {
                use tokio::io::AsyncReadExt;
                const MAX_CAPTURE_BYTES: usize = 512 * 1024;
                let effective_timeout = timeout_secs
                    .unwrap_or(DEFAULT_EXEC_TIMEOUT_SECS)
                    .clamp(1, MAX_EXEC_TIMEOUT_SECS);
                let piped_check = crate::checks::PipedCheck::prepare(command);
                let mut cmd = match &piped_check {
                    Some(p) => crate::shell::build_command_in("bash", &p.script),
                    None => build_shell_command(command),
                };
                cmd.stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .kill_on_drop(true);
                if let Some(c) = cwd {
                    cmd.current_dir(c);
                }
                let started = Instant::now();
                let mut child = cmd.spawn().context("spawn shell command")?;
                struct ProcessGroupGuard {
                    pid: Option<u32>,
                }
                impl Drop for ProcessGroupGuard {
                    fn drop(&mut self) {
                        if let Some(pid) = self.pid.take() {
                            kill_process_tree(pid);
                        }
                    }
                }
                let mut pg_guard = ProcessGroupGuard { pid: child.id() };
                let mut stdout_pipe = child.stdout.take();
                let mut stderr_pipe = child.stderr.take();

                // Shared live-output buffer for heartbeat emission.
                let live_output = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));

                // Reads a pipe until it closes, then sets it to `None`. What was read so far
                // stays in `captured` (bytes kept, bytes dropped) if the caller stops waiting.
                async fn drain_capped<R: tokio::io::AsyncRead + Unpin>(
                    r: &mut Option<R>,
                    cap: usize,
                    live: Option<&Mutex<Vec<u8>>>,
                    captured: &mut (Vec<u8>, usize),
                ) {
                    let Some(reader) = r.as_mut() else {
                        return;
                    };
                    let (out, dropped) = captured;
                    let mut buf = [0u8; 8192];
                    loop {
                        match reader.read(&mut buf).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                let take = n.min(cap.saturating_sub(out.len()));
                                out.extend_from_slice(&buf[..take]);
                                *dropped = dropped.saturating_add(n - take);
                                // Mirror into the live buffer for heartbeat readers.
                                if let Some(live) = live {
                                    if let Ok(mut guard) = live.lock() {
                                        guard.extend_from_slice(&buf[..n]);
                                        let excess = guard.len().saturating_sub(LIVE_OUTPUT_BYTES);
                                        guard.drain(..excess);
                                    }
                                }
                            }
                        }
                    }
                    *r = None;
                }

                // Heartbeat emitter: fires every ~2s while the command is running.
                let hb_live = live_output.clone();
                let hb_start = Instant::now();
                let _heartbeat = heartbeat_tx.map(|tx| {
                    HeartbeatGuard(tokio::spawn(async move {
                        loop {
                            tokio::time::sleep(Duration::from_millis(2000)).await;
                            let output_tail = live_output_tail(
                                &hb_live.lock().unwrap_or_else(|e| e.into_inner()),
                            );
                            let elapsed_ms = hb_start.elapsed().as_millis() as u64;
                            let beat = EffectHeartbeat {
                                elapsed_ms,
                                output_tail,
                            };
                            if tx.send(beat).is_err() {
                                break;
                            }
                        }
                    }))
                });

                let mut stdout_captured = (Vec::new(), 0usize);
                let mut stderr_captured = (Vec::new(), 0usize);
                // The command is over when the shell exits, not when the pipes close: a
                // process it left in the background keeps them open for as long as it runs.
                let (shell_exit, pipes_held) = {
                    let drain = async {
                        tokio::join!(
                            drain_capped(
                                &mut stdout_pipe,
                                MAX_CAPTURE_BYTES,
                                Some(&live_output),
                                &mut stdout_captured
                            ),
                            drain_capped(
                                &mut stderr_pipe,
                                MAX_CAPTURE_BYTES,
                                None,
                                &mut stderr_captured
                            ),
                        )
                    };
                    tokio::pin!(drain);
                    let mut closed = false;
                    let limit = Duration::from_secs(effective_timeout);
                    let shell_exit = tokio::time::timeout(limit, async {
                        loop {
                            tokio::select! {
                                status = child.wait() => break status,
                                _ = &mut drain, if !closed => closed = true,
                            }
                        }
                    })
                    .await;
                    let held = shell_exit.is_ok()
                        && !closed
                        && tokio::time::timeout(PIPE_CLOSE_GRACE, &mut drain)
                            .await
                            .is_err();
                    (shell_exit, held)
                };
                let (stdout_bytes, out_drop) = stdout_captured;
                let (stderr_bytes, err_drop) = stderr_captured;

                let mut background_note = String::new();
                let timed_out = shell_exit.is_err();
                let status = match shell_exit {
                    Ok(r) => {
                        // A process that moved to its own group (a daemon) is not ours to
                        // kill, and an empty group's id can be reused by a stranger.
                        let group = pg_guard
                            .pid
                            .take()
                            .filter(|&pid| pipes_held && crate::shell::process_group_exists(pid));
                        if pipes_held {
                            let stop = group.map_or_else(String::new, |pid| {
                                format!(
                                    " It is process group {pid}: stop it with \
                                     `kill -- -{pid}`. It is also stopped when Modesty exits."
                                )
                            });
                            background_note = format!(
                                "{STILL_RUNNING_NOTE} a process this command started. Output it \
                                 prints from now on is discarded, so redirect it to a file if \
                                 you need it.{stop}]\n"
                            );
                            // This task owns the process from here. It keeps reading so the
                            // process never blocks on a full pipe or gets SIGPIPE, and the
                            // guard kills the group if the runtime shuts down first.
                            pg_guard.pid = group;
                            tokio::spawn(async move {
                                let mut pg_guard = pg_guard;
                                let mut discard = ((Vec::new(), 0), (Vec::new(), 0));
                                tokio::join!(
                                    drain_capped(&mut stdout_pipe, 0, None, &mut discard.0),
                                    drain_capped(&mut stderr_pipe, 0, None, &mut discard.1),
                                );
                                pg_guard.pid = None;
                            });
                        }
                        r?
                    }
                    Err(_) => {
                        drop(pg_guard);
                        let _ = child.kill().await;
                        child.wait().await?
                    }
                };
                let mut s = background_note + &String::from_utf8_lossy(&stdout_bytes);
                if out_drop > 0 {
                    s.push_str(&format!(
                        "\n... [stdout capped: {} extra bytes omitted]",
                        out_drop
                    ));
                }
                if !stderr_bytes.is_empty() {
                    s.push_str(&format!(
                        "\n[stderr] {}",
                        String::from_utf8_lossy(&stderr_bytes)
                    ));
                }
                if err_drop > 0 {
                    s.push_str(&format!(
                        "\n... [stderr capped: {} extra bytes omitted]",
                        err_drop
                    ));
                }
                if let Some(hint) =
                    slow_command_hint(command, started.elapsed().as_secs(), false, rg_on_path())
                {
                    s.push('\n');
                    s.push_str(&hint);
                }
                if let Some(note) = piped_check.as_ref().and_then(|p| p.note()) {
                    s.push('\n');
                    s.push_str(&note);
                }
                if !status.success() {
                    if timed_out {
                        let so_far = if s.is_empty() {
                            String::new()
                        } else {
                            format!("\n[output before the timeout]\n{s}")
                        };
                        return Err(anyhow!(
                            "command timed out after {}s (pass a higher timeout_secs up to {}s if needed, or avoid scanning large directories like target/ and node_modules/){}",
                            effective_timeout,
                            MAX_EXEC_TIMEOUT_SECS,
                            so_far
                        ));
                    }
                    let low = s.to_ascii_lowercase();
                    if low.contains(".git/index.lock") && low.contains("permission denied") {
                        return Err(anyhow!(
                            "command failed ({}): {}\n[Hint: target git repository is not writable by this user; do not retry mutating git commands there. Check ownership or work in a writable clone/worktree.]",
                            status,
                            s
                        ));
                    }
                    return Err(anyhow!("command failed ({}): {}", status, s));
                }
                Ok(s)
            }
            EffectRequest::PluginTool {
                plugin, tool, args, ..
            } => Ok(format!("plugin {}.{} invoked with {}", plugin, tool, args)),
            EffectRequest::SendMessage {
                gateway,
                target,
                text,
            } => Ok(format!(
                "queued message via {} to {}: {}",
                gateway, target, text
            )),
            EffectRequest::SelfRebuild {
                change,
                rollback,
                card,
            } => crate::evolve::start(session_id, change, *rollback, card).await,
            EffectRequest::FileAttach { path, label } => {
                let p = Path::new(path);
                if !p.exists() {
                    return Err(anyhow!("file not found: {}", path));
                }
                if !p.is_file() {
                    return Err(anyhow!("not a file: {}", path));
                }
                let meta = fs::metadata(p)?;
                let size = meta.len();
                let name = p
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| path.clone());
                let label_part = label.as_deref().unwrap_or("");
                Ok(format!(
                    "attached {} ({} bytes{})",
                    name,
                    size,
                    if label_part.is_empty() {
                        String::new()
                    } else {
                        format!(", {}", label_part)
                    }
                ))
            }
            EffectRequest::WebSearch { query, count } => {
                self.web_or_off()?;
                let keys = self.search_keys();
                web_search_cascade(query, *count, None, None, &keys, &self.web_cache).await
            }
            EffectRequest::WebSearchEx {
                query,
                count,
                domain,
                recency,
            } => {
                self.web_or_off()?;
                let keys = self.search_keys();
                web_search_cascade(
                    query,
                    *count,
                    domain.as_deref(),
                    recency.as_deref(),
                    &keys,
                    &self.web_cache,
                )
                .await
            }
            EffectRequest::WebFetch { url } => {
                self.web_or_off()?;
                web_fetch(url, &self.web_cache).await
            }
        }
    }

    pub fn record_denied(
        &self,
        session_id: &str,
        req: &EffectRequest,
        reason: &str,
    ) -> EffectOutcome {
        let (stored, shown) = self.denial_texts(session_id, req, reason);
        self.remember_refusal(session_id, req, reason);
        let audit_id = self.audit_redacted(session_id, req, "denied", false, &stored);
        EffectOutcome {
            ok: false,
            status: "denied".to_string(),
            output: shown,
            audit_id,
        }
    }

    /// Async denied-effect path: offloads the audit fsync off Tokio worker threads.
    pub async fn record_denied_async(
        &self,
        session_id: &str,
        req: &EffectRequest,
        reason: &str,
    ) -> EffectOutcome {
        let (stored, shown) = self.denial_texts(session_id, req, reason);
        self.remember_refusal(session_id, req, reason);
        let audit_id = self
            .audit_redacted_async(session_id, req, "denied", false, &stored)
            .await;
        EffectOutcome {
            ok: false,
            status: "denied".to_string(),
            output: shown,
            audit_id,
        }
    }

    /// The reason kept in the audit log, and the text the model gets to see.
    fn denial_texts(
        &self,
        session_id: &str,
        req: &EffectRequest,
        reason: &str,
    ) -> (String, String) {
        let reason = self.redact(reason);
        if !is_policy_denial(&reason) {
            return (reason.clone(), reason);
        }
        if let Some(folder) = self.kept_folder(session_id, req) {
            let stored = format!("{reason} (a detour: deleting `{folder}` was refused)");
            return (
                self.redact(&stored),
                self.redact(&kept_hint(&reason, &folder)),
            );
        }
        let policy = self.policy.read().unwrap_or_else(|e| e.into_inner());
        let (blocked, ask_first, wipes) = match req {
            EffectRequest::ExecCommand { command, cwd, .. } => (
                policy.blocked_command(command, cwd.as_deref()),
                policy.ask_first_command(command, cwd.as_deref()),
                policy.wipes_too_much(command, cwd.as_deref()),
            ),
            _ => (None, None, false),
        };
        drop(policy);
        let hint = match (&blocked, &ask_first) {
            (None, Some(_)) if wipes => WIPE_HINT.to_string(),
            (None, Some(rule)) => ask_first_hint(rule),
            _ => policy_denial_hint(blocked.as_ref()),
        };
        let shown = format!("{reason}\n{hint}");
        let stored = match blocked.or(ask_first) {
            Some(b) if b.disguised => format!("{reason} (disguised form of `{}`)", b.pattern),
            _ => reason,
        };
        (stored, shown)
    }

    pub fn audit_recent(&self, limit: usize) -> Result<Vec<AuditRecord>> {
        self.audit.recent(limit)
    }

    pub fn audit_verify(&self) -> Result<AuditVerifyReport> {
        self.audit.verify_chain()
    }
}

fn norm_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn clip_preview(s: &str, max_chars: usize) -> String {
    let trimmed = s.trim();
    let count = trimmed.chars().count();
    if count <= max_chars {
        trimmed.to_string()
    } else {
        let head: String = trimmed.chars().take(max_chars.saturating_sub(3)).collect();
        format!("{head}...")
    }
}

fn diagnose_edit_mismatch(text: &str, old_str: &str, path_label: &str) -> String {
    let text_lines: Vec<&str> = text.lines().collect();
    let old_nonempty_norm = norm_ws(old_str);
    let old_nonempty_lines: Vec<String> = old_str
        .lines()
        .map(norm_ws)
        .filter(|l| !l.is_empty())
        .collect();
    let anchor = old_nonempty_lines.first().map(String::as_str).unwrap_or("");
    let window_len = old_str.lines().count().max(1);

    let mut candidates: Vec<(u8, usize, String)> = Vec::new();
    if !anchor.is_empty() {
        for (idx, line) in text_lines.iter().enumerate() {
            let line_norm = norm_ws(line);
            if line_norm.is_empty() {
                continue;
            }
            let line_no = idx + 1;
            let mut score = 0u8;

            if !old_nonempty_norm.is_empty() && idx + window_len <= text_lines.len() {
                let win_norm = norm_ws(&text_lines[idx..idx + window_len].join("\n"));
                if win_norm == old_nonempty_norm {
                    score = 3;
                }
            }
            if score == 0 && line_norm == anchor {
                score = 2;
            } else if score == 0
                && ((anchor.len() >= 4 && line_norm.contains(anchor))
                    || (line_norm.len() >= 6 && anchor.contains(&line_norm)))
            {
                score = 1;
            }
            if score > 0 {
                candidates.push((score, line_no, clip_preview(line, 64)));
            }
        }
    }

    candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let mut picked: Vec<(usize, String)> = Vec::new();
    for (_, line_no, preview) in candidates {
        if picked.iter().any(|(ln, _)| *ln == line_no) {
            continue;
        }
        picked.push((line_no, preview));
        if picked.len() >= 3 {
            break;
        }
    }

    if picked.is_empty() {
        format!(
            "old_str not found in {path_label}; no matching lines found — call read_file on {path_label} first and pass exact verbatim lines to replace"
        )
    } else {
        let hints: Vec<String> = picked
            .into_iter()
            .map(|(ln, prev)| format!("line {ln} ({prev:?})"))
            .collect();
        format!(
            "old_str not found in {path_label}; nearest candidate line(s): {} — call read_file on {path_label} first and pass exact verbatim lines (including indentation)",
            hints.join(", ")
        )
    }
}

/// The reason when the user taps no.
const DENIED_BY_USER: &str = "denied by user";

fn kept_hint(reason: &str, folder: &str) -> String {
    format!(
        "{reason}\n[Hint: deleting `{folder}` was refused a moment ago, and this would take something from it, so it did not run. That goes for every way to do it, such as single files, moving it, a script, another tool or a subagent, until the user writes again. Do not try again and do not ask again. Say in a sentence what is still there and go on without it.]"
    )
}

fn is_policy_denial(reason: &str) -> bool {
    reason == "denied by hard-deny policy"
        || reason == "denied by effect policy"
        || reason == "denied in subagent"
        || reason.ends_with("denied by Modesty effect policy")
}

/// What the model is told about a refusal. It used to say "revise the command", and one
/// agent did just that: it wrote `re''boot` until the filter let it through.
fn policy_denial_hint(blocked: Option<&BlockedCommand>) -> String {
    let rule = match blocked {
        Some(b) if protected_path(&b.pattern).is_some() => format!(
            "the owner's rule against `{}`, which covers every way to delete a folder, not only `rm`",
            b.pattern
        ),
        Some(b) => format!("the owner's rule against `{}`", b.pattern),
        None => "the owner's rules".to_string(),
    };
    format!(
        "[Hint: blocked by {rule}. Do not do the same thing another way: no rewording, quoting, encoding, script, other tool or subagent. If the task needs it, stop and tell the user what you wanted to run and why; an approval in chat does not lift the rule. If the rule matched by accident, a plain command that clearly does something else is fine.]"
    )
}

/// How long to wait for the names and sizes of the folders in a question.
const LOOK_FOR: Duration = Duration::from_secs(5);

const WIPE_HINT: &str = "[Hint: deleting a whole home folder, drive or system folder is always refused, and no approval lifts that. Do not do it another way or in smaller steps. If only certain folders in there should go, name them; the user is then asked about those.]";

/// For a command that needs approval, refused where nobody can give it.
fn ask_first_hint(rule: &BlockedCommand) -> String {
    format!(
        "[Hint: the owner approves `{}` each time, and nobody can do that here. Run it with `terminal` in the main chat, which asks the user first.]",
        rule.pattern
    )
}

fn annotate_fs_permission_err(err: std::io::Error, op: &str, path: &str) -> anyhow::Error {
    if err.kind() == std::io::ErrorKind::PermissionDenied {
        anyhow!(
            "failed to {op} {path}: {err}\n[Hint: path is not writable by this user; do not retry editing this path. Check ownership/permissions or work in a writable worktree.]"
        )
    } else {
        anyhow!("failed to {op} {path}: {err}")
    }
}
