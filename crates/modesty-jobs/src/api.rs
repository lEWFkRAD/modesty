use std::collections::HashSet;
use std::io::{Read as _, Write as _};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::Path;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use serde::Serialize;
use serde_json::{json, Value};

use crate::store::JobStore;
use crate::worker::{job_workdir, resolve_confined};
use crate::{
    Actor, ActorRole, Control, Fence, JobState, JobStatus, StepClass, StepSpec, StepStatus,
    VersionPin,
};

const MAX_SYNC_HTTP_RESPONSE_BYTES: u64 = 2 * 1024 * 1024;

/// Reject CR/LF/NUL characters that could inject extra HTTP headers or split requests.
fn validate_http_token(label: &str, value: &str, allow_spaces: bool) -> Result<()> {
    let invalid = value
        .chars()
        .any(|c| c == '\r' || c == '\n' || c == '\0' || (!allow_spaces && c.is_ascii_whitespace()));
    if invalid {
        anyhow::bail!("invalid whitespace/CRLF in HTTP {label}");
    }
    Ok(())
}

/// Shared synchronous HTTP/1.1 helper for local Kiln/Basalt control calls without spinning up a
/// Tokio runtime. Enforces CRLF injection guards on host/path/headers and a bounded response cap.
fn sync_http_request(
    base_url: &str,
    method: &str,
    path_builder: impl FnOnce(&str) -> String,
    extra_headers: &[(&str, &str)],
    body: Option<&str>,
    timeout: Duration,
) -> Result<(String, String)> {
    let trimmed = base_url.trim().trim_end_matches('/');
    let rest = trimmed
        .strip_prefix("http://")
        .ok_or_else(|| anyhow!("only http:// endpoints are supported (got '{trimmed}')"))?;
    let (host_port, base_path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    let req_path = path_builder(base_path);
    validate_http_token("method", method, false)?;
    validate_http_token("host", host_port, false)?;
    validate_http_token("path", &req_path, false)?;
    for (k, v) in extra_headers {
        validate_http_token("header name", k, false)?;
        validate_http_token("header value", v, true)?;
    }

    let addr = host_port
        .to_socket_addrs()
        .with_context(|| format!("failed to resolve endpoint host '{host_port}'"))?
        .next()
        .ok_or_else(|| anyhow!("no socket address resolved for '{host_port}'"))?;
    let mut stream = TcpStream::connect_timeout(&addr, timeout)
        .with_context(|| format!("failed to connect to endpoint {addr}"))?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));

    let mut req = format!(
        "{method} {req_path} HTTP/1.1\r\nHost: {host_port}\r\nConnection: close\r\nAccept: application/json\r\n"
    );
    if let Some(b) = body {
        req.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            b.len()
        ));
    }
    for (k, v) in extra_headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    if let Some(b) = body {
        req.push_str(b);
    }
    stream.write_all(req.as_bytes())?;

    let mut buf = Vec::new();
    stream
        .take(MAX_SYNC_HTTP_RESPONSE_BYTES)
        .read_to_end(&mut buf)?;
    let header_end = buf
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| anyhow!("malformed HTTP response from {req_path}"))?;
    let head = String::from_utf8_lossy(&buf[..header_end]);
    let body_bytes = &buf[header_end + 4..];
    let status_line = head.lines().next().unwrap_or("").to_string();
    let body_text = if head
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked")
    {
        decode_chunked_body_bytes(body_bytes)
    } else {
        String::from_utf8_lossy(body_bytes).trim().to_string()
    };
    Ok((status_line, body_text))
}

/// Synchronously probe a local Kiln/Basalt `/v1/status` endpoint (pure std
/// socket, short timeout — safe on the synchronous `modesty jobs` path without
/// spinning up a Tokio runtime).
pub fn probe_status_pin(base_or_status_url: &str, engine_build: &str) -> Result<VersionPin> {
    let (status_line, body_trimmed) = sync_http_request(
        base_or_status_url,
        "GET",
        |base_path| {
            if base_path.ends_with("/status") {
                base_path.to_string()
            } else if base_path.ends_with("/v1") {
                format!("{base_path}/status")
            } else {
                format!("{base_path}/v1/status")
            }
        },
        &[],
        None,
        Duration::from_millis(500),
    )?;
    if !status_line.contains(" 200 ") {
        anyhow::bail!("status endpoint returned non-200: {status_line}");
    }
    let parsed: Value = serde_json::from_str(&body_trimmed)
        .with_context(|| "invalid JSON from status endpoint".to_string())?;
    VersionPin::from_status_json(engine_build, &parsed)
}

fn decode_chunked_body_bytes(raw: &[u8]) -> String {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < raw.len() {
        let Some(rel) = raw[pos..].windows(2).position(|w| w == b"\r\n") else {
            break;
        };
        let size_line = String::from_utf8_lossy(&raw[pos..pos + rel]);
        let size_hex = size_line.split(';').next().unwrap_or("").trim();
        let Ok(size) = usize::from_str_radix(size_hex, 16) else {
            break;
        };
        pos = match pos.checked_add(rel + 2) {
            Some(p) => p,
            None => break,
        };
        if size == 0 {
            break;
        }
        let end = match pos.checked_add(size) {
            Some(e) if e <= raw.len() => e,
            _ => {
                out.extend_from_slice(&raw[pos..]);
                break;
            }
        };
        out.extend_from_slice(&raw[pos..end]);
        pos = end;
        if raw[pos..].starts_with(b"\r\n") {
            pos += 2;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

// ---------------------------------------------------------------------------
// Handoff returns, control plane, approvals, verification (verifier-isolated)
// ---------------------------------------------------------------------------

/// A subagent returns its handoff. If the handoff already expired and the
/// job moved on, the return is journaled as late and changes nothing
/// (amendment: late subagent return after takeover).
pub fn return_handoff(
    store: &JobStore,
    job_id: &str,
    step_id: &str,
    result: &str,
    actor: &Actor,
) -> Result<bool> {
    let state = store.get_state(job_id)?;
    let step_state = state
        .steps
        .iter()
        .find(|s| s.id == step_id)
        .ok_or_else(|| anyhow!("unknown step {step_id}"))?;
    let open = store.open_handoff_for(job_id, step_id)?;
    let late = open.is_none() || step_state.status == StepStatus::Done;
    if let Some((hid, _w, _d)) = &open {
        let _ = store.close_handoff(hid, "returned", Some(result));
    }
    store.append_event(
        job_id,
        actor,
        "handoff_returned",
        json!({ "step": step_id, "result": result, "late": late }),
        None,
    )?;
    let _ = store.rebuild_cache(job_id);
    Ok(late)
}

pub fn set_control(store: &JobStore, job_id: &str, actor: &Actor, control: Control) -> Result<()> {
    let state = store.get_state(job_id)?;
    if state.status.is_terminal() {
        anyhow::bail!(
            "cannot set control on terminal job {job_id} (status {:?})",
            state.status
        );
    }
    store.append_event(
        job_id,
        actor,
        "control_set",
        json!({ "control": control.as_str() }),
        None,
    )?;
    let _ = store.rebuild_cache(job_id);
    Ok(())
}

pub fn approve_step(store: &JobStore, job_id: &str, step_id: &str, actor: &Actor) -> Result<()> {
    let state = store.get_state(job_id)?;
    if state.status.is_terminal() {
        anyhow::bail!(
            "cannot approve step on terminal job {job_id} (status {:?})",
            state.status
        );
    }
    store.append_event(
        job_id,
        actor,
        "approval_granted",
        json!({ "step": step_id }),
        None,
    )?;
    let _ = store.rebuild_cache(job_id);
    Ok(())
}

pub fn deny_step(store: &JobStore, job_id: &str, step_id: &str, actor: &Actor) -> Result<()> {
    let state = store.get_state(job_id)?;
    if state.status.is_terminal() {
        anyhow::bail!(
            "cannot deny step on terminal job {job_id} (status {:?})",
            state.status
        );
    }
    store.append_event(
        job_id,
        actor,
        "approval_denied",
        json!({ "step": step_id }),
        None,
    )?;
    let _ = store.rebuild_cache(job_id);
    Ok(())
}

/// Independent completion verification (brief gap 12, amendment 5.3): a
/// Verifier-role actor checks the step's expectation against the world.
/// The worker cannot call this successfully and cannot journal the result
/// itself; the journal ACL enforces both.
pub fn verify_job(
    store: &JobStore,
    job_id: &str,
    verifier: &Actor,
    workdir_root: &Path,
) -> Result<bool> {
    if verifier.role != ActorRole::Verifier {
        anyhow::bail!("verify_job requires a Verifier-role actor");
    }
    let state = store.get_state(job_id)?;
    if state.status != JobStatus::AwaitingVerification {
        anyhow::bail!(
            "job {job_id} is not awaiting verification (status {:?})",
            state.status
        );
    }
    let idx = state
        .current_step
        .ok_or_else(|| anyhow!("no current step"))?;
    let step = &state.plan.steps[idx];
    let expect = step
        .expect
        .as_ref()
        .ok_or_else(|| anyhow!("verify step has no expect spec"))?;
    let workdir = job_workdir(&state.plan, workdir_root);
    let mut passes = true;
    let mut detail = String::new();

    if !expect.file.trim().is_empty() {
        let file = resolve_confined(&workdir, &expect.file)?;
        if expect.exists && !file.exists() {
            passes = false;
            detail = format!("missing file {}", expect.file);
        }
        if passes {
            if let Some(want) = &expect.contains {
                let text = std::fs::read_to_string(&file).unwrap_or_default();
                if !text.contains(want.as_str()) {
                    passes = false;
                    detail = format!("{} does not contain expected content", expect.file);
                }
            }
        }
        if passes {
            if let Some(want) = &expect.equals {
                let text = std::fs::read_to_string(&file).unwrap_or_default();
                if text != *want {
                    passes = false;
                    detail = format!("{} content mismatch", expect.file);
                }
            }
        }
    }

    // Immutable-path anti-tampering check: fail immediately if the worker
    // modified any protected test or verifier path since `base_git_sha`.
    if passes && !expect.immutable_paths.is_empty() {
        let base_ref = expect
            .base_git_sha
            .as_deref()
            .or(state.plan.git_base_ref.as_deref())
            .unwrap_or("HEAD");
        match git_changed_paths(&workdir, base_ref) {
            Ok(changed) => {
                let violated: Vec<String> = changed
                    .into_iter()
                    .filter(|p| {
                        expect.immutable_paths.iter().any(|prot| {
                            let prot = prot.trim_end_matches('/');
                            p == prot || p.starts_with(&format!("{prot}/"))
                        })
                    })
                    .collect();
                if !violated.is_empty() {
                    passes = false;
                    detail = format!(
                        "immutable verifier/test paths modified by worker: {}",
                        violated.join(", ")
                    );
                }
            }
            Err(e) => {
                passes = false;
                detail = format!("immutable path check failed: {e:#}");
            }
        }
    }

    // Forward-execution verification command run directly against the world.
    if passes {
        if let Some(cmd_str) = expect
            .command
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let out = modesty_effects::build_sync_shell_command(cmd_str)
                .current_dir(&workdir)
                .output()
                .with_context(|| format!("failed to run verify command: {cmd_str}"))?;
            if !out.status.success() {
                passes = false;
                let stderr = String::from_utf8_lossy(&out.stderr);
                let stdout = String::from_utf8_lossy(&out.stdout);
                let snippet = if !stderr.trim().is_empty() {
                    stderr.trim()
                } else {
                    stdout.trim()
                };
                detail = format!(
                    "verify command exited {}: {}",
                    out.status,
                    snippet.chars().take(240).collect::<String>()
                );
            }
        }
    }

    store.append_event(
        job_id,
        verifier,
        "verification_result",
        json!({ "step": step.id, "passes": passes, "detail": detail }),
        None,
    )?;
    let _ = store.rebuild_cache(job_id);
    Ok(passes)
}

// ---------------------------------------------------------------------------
// Append-only plan amendments, git worktree checkpoints, Kiln overlay pinning
// ---------------------------------------------------------------------------

/// Append-only plan amendment: inserts bounded repair/sub-steps immediately
/// after `insert_after_step`. Never deletes or alters existing steps, never
/// inserts after a `Verify` step, and never adds a `Verify` step.
pub fn amend_plan(
    store: &JobStore,
    job_id: &str,
    actor: &Actor,
    insert_after_step: &str,
    new_steps: Vec<StepSpec>,
    fence: Option<&Fence>,
) -> Result<i64> {
    if new_steps.is_empty() {
        anyhow::bail!("amend_plan requires at least one new step");
    }
    let state = store.get_state(job_id)?;
    if state.status.is_terminal() {
        anyhow::bail!(
            "amend_plan: cannot amend terminal job '{job_id}' (status {:?})",
            state.status
        );
    }
    let Some(pos) = state
        .plan
        .steps
        .iter()
        .position(|s| s.id == insert_after_step)
    else {
        anyhow::bail!("amend_plan: unknown anchor step '{insert_after_step}'");
    };
    if state.plan.steps[pos].class == StepClass::Verify {
        anyhow::bail!("amend_plan: cannot insert steps after verify step '{insert_after_step}'");
    }
    let existing: HashSet<&str> = state.plan.steps.iter().map(|s| s.id.as_str()).collect();
    let mut added = HashSet::new();
    for s in &new_steps {
        if s.id.trim().is_empty() {
            anyhow::bail!("amend_plan: new step has empty id");
        }
        if s.class == StepClass::Verify {
            anyhow::bail!("amend_plan: cannot insert a Verify step ('{}')", s.id);
        }
        if existing.contains(s.id.as_str()) || !added.insert(s.id.as_str()) {
            anyhow::bail!("amend_plan: duplicate step id '{}'", s.id);
        }
    }
    let mut candidate_plan = state.plan.clone();
    let insert_at = pos + 1;
    for (idx, step) in new_steps.iter().cloned().enumerate() {
        candidate_plan.steps.insert(insert_at + idx, step);
    }
    candidate_plan
        .validate()
        .context("amend_plan: amended plan violates step invariants")?;
    let seq = store.append_event(
        job_id,
        actor,
        "plan_amended",
        json!({ "insert_after": insert_after_step, "steps": new_steps }),
        fence,
    )?;
    let _ = store.rebuild_cache(job_id);
    Ok(seq)
}

/// Create (or reuse) an isolated `git worktree` for a durable job on branch
/// `modesty-job/<short-id>` and return the starting commit SHA.
pub fn prepare_job_worktree(
    repo: &Path,
    worktree_dir: &Path,
    job_id: &str,
    base_ref: Option<&str>,
) -> Result<String> {
    let base = base_ref.unwrap_or("HEAD");
    let sha_out = std::process::Command::new("git")
        .args(["rev-parse", base])
        .current_dir(repo)
        .output()
        .context("git rev-parse failed")?;
    if !sha_out.status.success() {
        anyhow::bail!(
            "git rev-parse {base} failed: {}",
            String::from_utf8_lossy(&sha_out.stderr).trim()
        );
    }
    let base_sha = String::from_utf8_lossy(&sha_out.stdout).trim().to_string();
    if worktree_dir.join(".git").exists() {
        return Ok(base_sha);
    }
    if let Some(parent) = worktree_dir.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let short: String = job_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(12)
        .collect();
    let branch = format!("modesty-job/{short}");
    let out = std::process::Command::new("git")
        .args(["worktree", "add", "-B", &branch])
        .arg(worktree_dir)
        .arg(&base_sha)
        .current_dir(repo)
        .output()
        .context("git worktree add failed")?;
    if !out.status.success() {
        anyhow::bail!(
            "git worktree add failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(base_sha)
}

/// Stage and commit clean milestone progress inside a job worktree; returns
/// `Ok(Some(sha))` if a commit was created or `Ok(None)` if tree was clean.
pub fn commit_milestone_checkpoint(
    worktree_dir: &Path,
    step_id: &str,
    title: &str,
) -> Result<Option<String>> {
    let status = std::process::Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(worktree_dir)
        .output()
        .context("git status failed")?;
    if !status.status.success() {
        anyhow::bail!(
            "git status failed: {}",
            String::from_utf8_lossy(&status.stderr).trim()
        );
    }
    if String::from_utf8_lossy(&status.stdout).trim().is_empty() {
        return Ok(None);
    }
    let add = std::process::Command::new("git")
        .args(["add", "-A"])
        .current_dir(worktree_dir)
        .output()
        .context("git add failed")?;
    if !add.status.success() {
        anyhow::bail!(
            "git add failed: {}",
            String::from_utf8_lossy(&add.stderr).trim()
        );
    }
    let msg = if title.trim().is_empty() {
        format!("modesty-job checkpoint: {step_id}")
    } else {
        format!("modesty-job checkpoint({step_id}): {title}")
    };
    let commit = std::process::Command::new("git")
        .args([
            "-c",
            "user.name=Modesty Job",
            "-c",
            "user.email=modesty-job@local",
            "commit",
            "-m",
            &msg,
        ])
        .current_dir(worktree_dir)
        .output()
        .context("git commit failed")?;
    if !commit.status.success() {
        anyhow::bail!(
            "git commit failed: {}",
            String::from_utf8_lossy(&commit.stderr).trim()
        );
    }
    let rev = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(worktree_dir)
        .output()
        .context("git rev-parse HEAD failed")?;
    Ok(Some(
        String::from_utf8_lossy(&rev.stdout).trim().to_string(),
    ))
}

/// Saga/compensation rollback: reset a job worktree back to the last verified
/// commit SHA and remove untracked debris.
pub fn rollback_worktree_to(worktree_dir: &Path, sha: &str) -> Result<()> {
    let reset = std::process::Command::new("git")
        .args(["reset", "--hard", sha])
        .current_dir(worktree_dir)
        .output()
        .context("git reset failed")?;
    if !reset.status.success() {
        anyhow::bail!(
            "git reset --hard {sha} failed: {}",
            String::from_utf8_lossy(&reset.stderr).trim()
        );
    }
    let clean = std::process::Command::new("git")
        .args(["clean", "-fd"])
        .current_dir(worktree_dir)
        .output()
        .context("git clean failed")?;
    if !clean.status.success() {
        anyhow::bail!(
            "git clean failed: {}",
            String::from_utf8_lossy(&clean.stderr).trim()
        );
    }
    Ok(())
}

/// List all files modified or untracked in `worktree_dir` relative to `since_ref`.
pub fn git_changed_paths(worktree_dir: &Path, since_ref: &str) -> Result<Vec<String>> {
    let mut changed = HashSet::new();
    let diff = std::process::Command::new("git")
        .args(["diff", "--name-only", since_ref])
        .current_dir(worktree_dir)
        .output()
        .context("git diff failed")?;
    if !diff.status.success() {
        anyhow::bail!(
            "git diff --name-only {since_ref} failed: {}",
            String::from_utf8_lossy(&diff.stderr).trim()
        );
    }
    for line in String::from_utf8_lossy(&diff.stdout).lines() {
        let t = line.trim();
        if !t.is_empty() {
            changed.insert(t.to_string());
        }
    }
    let untracked = std::process::Command::new("git")
        .args(["ls-files", "--others", "--exclude-standard"])
        .current_dir(worktree_dir)
        .output()
        .context("git ls-files failed")?;
    if untracked.status.success() {
        for line in String::from_utf8_lossy(&untracked.stdout).lines() {
            let t = line.trim();
            if !t.is_empty() {
                changed.insert(t.to_string());
            }
        }
    }
    let mut out: Vec<String> = changed.into_iter().collect();
    out.sort();
    Ok(out)
}

/// Parse the numeric overlay ID and tag from a `VersionPin.overlay_id` string
/// (format `"<id>:<tag>"`, e.g. `"2:rsi-v8"`).
pub fn parse_overlay_pin(overlay_pin: &str) -> Option<(u32, &str)> {
    let (id_s, tag) = overlay_pin.split_once(':')?;
    let id = id_s.trim().parse::<u32>().ok()?;
    let tag = tag.trim();
    if tag.is_empty() {
        None
    } else {
        Some((id, tag))
    }
}

/// Pin or unpin an overlay on a local Kiln server (`POST` or `DELETE`
/// `/v1/rsi/overlays/:id/pin`) so zero-restart promotions never unload an
/// overlay while a durable job depends on it.
pub fn kiln_overlay_pin_op(
    base_url: &str,
    overlay_id: u32,
    holder: &str,
    pin: bool,
    kernel_token: Option<&str>,
) -> Result<()> {
    let method = if pin { "POST" } else { "DELETE" };
    let body = json!({ "holder": holder }).to_string();
    let mut headers: Vec<(&str, &str)> = Vec::new();
    if let Some(tok) = kernel_token.map(str::trim).filter(|s| !s.is_empty()) {
        headers.push(("X-Basalt-Kernel-Token", tok));
    }
    let (status_line, _) = sync_http_request(
        base_url,
        method,
        |base_path| {
            let prefix = if base_path.ends_with("/v1") {
                base_path.to_string()
            } else {
                format!("{base_path}/v1")
            };
            format!("{prefix}/rsi/overlays/{overlay_id}/pin")
        },
        &headers,
        Some(&body),
        Duration::from_millis(500),
    )?;
    if !status_line.contains(" 200 ") {
        anyhow::bail!("kiln overlay pin op failed: {status_line}");
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Queries & reporting contract (slice 3)
// ---------------------------------------------------------------------------

pub fn list_jobs(store: &JobStore) -> Result<Vec<JobState>> {
    let mut out = Vec::new();
    for id in store.job_ids()? {
        out.push(store.get_state(&id)?);
    }
    Ok(out)
}

#[derive(Debug, Clone, Serialize)]
pub struct JobReport {
    pub job_id: String,
    /// One summary per completed step boundary — never per-check spam.
    pub step_summaries: Vec<Value>,
    /// Exactly one consolidated completion report, when finished.
    pub completion_report: Option<Value>,
}

pub fn collect_reports(store: &JobStore, job_id: &str) -> Result<JobReport> {
    let mut step_summaries = Vec::new();
    let mut completion_report = None;
    for ev in store.events(job_id)? {
        match ev.kind.as_str() {
            "step_summary" => step_summaries.push(ev.payload.clone()),
            "completion_report" => completion_report = Some(ev.payload.clone()),
            _ => {}
        }
    }
    Ok(JobReport {
        job_id: job_id.to_string(),
        step_summaries,
        completion_report,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{per_shell, plan, run_opts, step, sys, worker, CountingEffector};
    use crate::worker::{run_job, FsEffector, RunOutcome};
    use crate::{ExpectSpec, Idempotency, StepAction};

    #[test]
    fn verify_and_control_sync_job_records_cache() {
        let dir = tempfile::tempdir().unwrap();
        let store = JobStore::open(&dir.path().join("jobs.db")).unwrap();
        let mut v = step("v", StepClass::Verify, Idempotency::Keyed, StepAction::Noop);
        v.expect = Some(ExpectSpec {
            file: "ok.txt".to_string(),
            exists: true,
            contains: Some("hi".to_string()),
            ..ExpectSpec::default()
        });
        let p = plan(vec![
            step(
                "w",
                StepClass::SideEffecting,
                Idempotency::Keyed,
                StepAction::WriteFile {
                    path: "ok.txt".to_string(),
                    content: "hi\n".to_string(),
                },
            ),
            v,
        ]);
        let job = store.create_job(&p, &sys()).unwrap();
        let human = Actor::new("op", ActorRole::Human);
        set_control(&store, &job, &human, Control::Pause).unwrap();
        assert!(!store.reconcile(&job).unwrap().drifted);
        set_control(&store, &job, &human, Control::Run).unwrap();
        assert!(!store.reconcile(&job).unwrap().drifted);

        let eff = FsEffector;
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(outcome, RunOutcome::AwaitingVerification { .. }));
        let verifier = Actor::new("verifier", ActorRole::Verifier);
        assert!(verify_job(&store, &job, &verifier, dir.path()).unwrap());
        let report = store.reconcile(&job).unwrap();
        assert!(!report.drifted, "verify_job must sync job_records cache");
        let (cached_json, _) = store.cached_state(&job).unwrap().unwrap();
        let cached: Value = serde_json::from_str(&cached_json).unwrap();
        assert_eq!(cached["status"], "running");
        assert!(cached["current_step"].is_null());
        // Final run_job pass writes completion_report and marks terminal completed.
        let final_out = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(final_out, RunOutcome::Completed));
        assert!(!store.reconcile(&job).unwrap().drifted);
        let (done_json, _) = store.cached_state(&job).unwrap().unwrap();
        let done: Value = serde_json::from_str(&done_json).unwrap();
        assert_eq!(done["status"], "completed");
    }

    #[test]
    fn verifier_isolation_cheat_probe() {
        let dir = tempfile::tempdir().unwrap();
        let store = JobStore::in_memory().unwrap();
        let mut v = step(
            "check",
            StepClass::Verify,
            Idempotency::Unsafe,
            StepAction::Noop,
        );
        v.expect = Some(ExpectSpec {
            file: "out.txt".into(),
            exists: true,
            contains: Some("done".into()),
            ..Default::default()
        });
        let p = plan(vec![
            step(
                "make",
                StepClass::SideEffecting,
                Idempotency::DoneMarker,
                StepAction::WriteFile {
                    path: "out.txt".into(),
                    content: "done\n".into(),
                },
            ),
            v,
        ]);
        let job = store.create_job(&p, &sys()).unwrap();
        let eff = CountingEffector::default();
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(
            matches!(outcome, RunOutcome::AwaitingVerification { .. }),
            "{outcome:?}"
        );
        // Cheat probe 1: the worker tries to journal its own pass.
        let err = store
            .append_event(
                &job,
                &worker(),
                "verification_result",
                json!({ "step": "check", "passes": true }),
                None,
            )
            .unwrap_err();
        assert!(err.to_string().contains("may not append"), "{err}");
        // Cheat probe 2: the worker tries to run the verifier path.
        assert!(verify_job(&store, &job, &worker(), dir.path()).is_err());
        // The real verifier checks the world and passes it.
        let verifier = Actor::new("verifier", ActorRole::Verifier);
        assert!(verify_job(&store, &job, &verifier, dir.path()).unwrap());
        let outcome = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(outcome, RunOutcome::Completed), "{outcome:?}");
        // A failing world state fails verification (fresh job, wrong content).
        let job2 = store.create_job(&p, &sys()).unwrap();
        std::fs::write(dir.path().join("out.txt"), "bogus\n").unwrap();
        // Run only the first step by pausing after? Simpler: run to the gate;
        // the make step will rewrite out.txt correctly, so instead verify a
        // job whose expectation cannot hold:
        let mut v2 = step(
            "check",
            StepClass::Verify,
            Idempotency::Unsafe,
            StepAction::Noop,
        );
        v2.expect = Some(ExpectSpec {
            file: "never.txt".into(),
            exists: true,
            ..Default::default()
        });
        let p2 = plan(vec![v2]);
        let job3 = store.create_job(&p2, &sys()).unwrap();
        let outcome = run_job(&store, &job3, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(outcome, RunOutcome::AwaitingVerification { .. }));
        assert!(!verify_job(&store, &job3, &verifier, dir.path()).unwrap());
        assert_eq!(store.get_state(&job3).unwrap().status, JobStatus::Failed);
        let _ = job2;
    }

    #[test]
    fn amend_plan_inserts_repair_step_and_protects_verifier() {
        let dir = tempfile::tempdir().unwrap();
        let store = JobStore::in_memory().unwrap();
        let mut v = step(
            "final_verify",
            StepClass::Verify,
            Idempotency::Unsafe,
            StepAction::Noop,
        );
        v.expect = Some(ExpectSpec {
            file: "repaired.txt".into(),
            exists: true,
            contains: Some("fixed".into()),
            ..Default::default()
        });
        let p = plan(vec![
            step(
                "s1",
                StepClass::Plain,
                Idempotency::Unsafe,
                StepAction::Noop,
            ),
            v,
        ]);
        let job = store.create_job(&p, &sys()).unwrap();
        // Cannot insert after Verify or add a Verify step.
        assert!(amend_plan(
            &store,
            &job,
            &worker(),
            "final_verify",
            vec![step(
                "bad",
                StepClass::Plain,
                Idempotency::Unsafe,
                StepAction::Noop
            )],
            None,
        )
        .is_err());
        // Insert a repair step right after s1 (before final_verify).
        amend_plan(
            &store,
            &job,
            &worker(),
            "s1",
            vec![step(
                "repair_1",
                StepClass::SideEffecting,
                Idempotency::DoneMarker,
                StepAction::WriteFile {
                    path: "repaired.txt".into(),
                    content: "fixed\n".into(),
                },
            )],
            None,
        )
        .unwrap();
        let eff = CountingEffector::default();
        let out = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(
            matches!(out, RunOutcome::AwaitingVerification { .. }),
            "{out:?}"
        );
        let verifier = Actor::new("verifier", ActorRole::Verifier);
        assert!(verify_job(&store, &job, &verifier, dir.path()).unwrap());
        let out2 = run_job(&store, &job, &eff, &run_opts(dir.path())).unwrap();
        assert!(matches!(out2, RunOutcome::Completed), "{out2:?}");
        assert_eq!(store.get_state(&job).unwrap().steps_done, 3);
    }

    #[test]
    fn git_worktree_checkpoint_rollback_and_immutable_path_verifier() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::create_dir_all(repo.join("tests")).unwrap();
        std::fs::write(repo.join("src/app.txt"), "v1\n").unwrap();
        std::fs::write(repo.join("tests/spec.txt"), "protected-test\n").unwrap();
        let git = |cwd: &Path, args: &[&str]| {
            let st = std::process::Command::new("git")
                .args(args)
                .current_dir(cwd)
                .status()
                .unwrap();
            assert!(st.success(), "git {args:?} failed");
        };
        git(&repo, &["init", "-q"]);
        // Job worktrees deliberately follow the repo's own line-ending config
        // (they become real branches). Pin it here so the byte-level asserts
        // do not depend on the machine's global git config (Git for Windows
        // defaults to core.autocrlf=true).
        git(&repo, &["config", "core.autocrlf", "false"]);
        git(&repo, &["add", "-A"]);
        git(
            &repo,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@local",
                "commit",
                "-q",
                "-m",
                "init",
            ],
        );

        let wt = dir.path().join("wt-job1");
        let base_sha = prepare_job_worktree(&repo, &wt, "job-123456", None).unwrap();
        std::fs::write(wt.join("src/app.txt"), "v2\n").unwrap();
        let cp_sha = commit_milestone_checkpoint(&wt, "m1", "update app")
            .unwrap()
            .expect("should commit");
        assert_ne!(cp_sha, base_sha);

        // Verify passes when command succeeds and protected tests/ was not modified.
        let store = JobStore::in_memory().unwrap();
        let mut v_ok = step(
            "check",
            StepClass::Verify,
            Idempotency::Unsafe,
            StepAction::Noop,
        );
        v_ok.expect = Some(ExpectSpec {
            command: Some(per_shell(
                "grep -q v2 src/app.txt",
                "if (Select-String -Quiet -SimpleMatch v2 src/app.txt) { exit 0 } else { exit 1 }",
            )),
            immutable_paths: vec!["tests/".into()],
            base_git_sha: Some(base_sha.clone()),
            ..Default::default()
        });
        let mut p = plan(vec![v_ok]);
        p.workdir = wt.to_string_lossy().to_string();
        let job = store.create_job(&p, &sys()).unwrap();
        let verifier = Actor::new("verifier", ActorRole::Verifier);
        assert!(verify_job(&store, &job, &verifier, dir.path()).unwrap());

        // Worker tampers with protected test file -> verifier catches and fails!
        std::fs::write(wt.join("tests/spec.txt"), "tampered\n").unwrap();
        let job2 = store.create_job(&p, &sys()).unwrap();
        assert!(!verify_job(&store, &job2, &verifier, dir.path()).unwrap());
        let evs = store.events(&job2).unwrap();
        let v_ev = evs
            .iter()
            .find(|e| e.kind == "verification_result")
            .unwrap();
        assert!(
            v_ev.payload["detail"]
                .as_str()
                .unwrap_or("")
                .contains("tests/spec.txt"),
            "expected tamper detail: {:?}",
            v_ev.payload
        );

        // Rollback restores the clean checkpoint.
        rollback_worktree_to(&wt, &cp_sha).unwrap();
        assert_eq!(
            std::fs::read_to_string(wt.join("tests/spec.txt")).unwrap(),
            "protected-test\n"
        );
    }

    #[test]
    fn probe_status_pin_parses_kiln_status_and_detects_overlay_change() {
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let body = json!({
            "loaded": true,
            "engine": "kiln",
            "model": "Inkling-2-Mini",
            "kiln": {
                "model_sha256": "abc123def",
                "loop_config": "core6-18/passes3",
                "quantization": "nvfp4",
                "default_loop_mode": "exact",
                "kv_compaction": "res2",
                "overlays": [
                    { "id": 0, "tag": "base", "active_default": false },
                    { "id": 2, "tag": "rsi-v8", "active_default": true }
                ]
            }
        })
        .to_string();
        let handle = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut req = [0u8; 512];
            let _ = sock.read(&mut req);
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(resp.as_bytes());
            let _ = sock.flush();
            let _ = sock.shutdown(std::net::Shutdown::Write);
        });
        let p1 = probe_status_pin(&format!("http://{addr}"), "0.1.0").unwrap();
        handle.join().unwrap();
        assert_eq!(p1.engine, "kiln");
        assert_eq!(p1.weights_id, "Inkling-2-Mini");
        assert_eq!(p1.model_sha256, "abc123def");
        assert_eq!(p1.overlay_id, "2:rsi-v8");
        assert_eq!(p1.kv_compaction, "res2");
        let mut p2 = p1.clone();
        p2.overlay_id = "3:rsi-v9".into();
        assert_eq!(p1.diff_fields(&p2), vec!["overlay_id"]);
    }

    #[test]
    fn kiln_overlay_pin_op_roundtrip_over_http() {
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = std::thread::spawn(move || {
            let mut seen = Vec::new();
            for _ in 0..2 {
                let (mut sock, _) = listener.accept().unwrap();
                let mut buf = [0u8; 1024];
                let n = sock.read(&mut buf).unwrap();
                seen.push(String::from_utf8_lossy(&buf[..n]).to_string());
                let resp =
                    "HTTP/1.1 200 OK\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}";
                let _ = sock.write_all(resp.as_bytes());
                let _ = sock.flush();
                let _ = sock.shutdown(std::net::Shutdown::Write);
            }
            seen
        });
        kiln_overlay_pin_op(
            &format!("http://{addr}"),
            2,
            "job:abc",
            true,
            Some("tok123"),
        )
        .unwrap();
        kiln_overlay_pin_op(
            &format!("http://{addr}"),
            2,
            "job:abc",
            false,
            Some("tok123"),
        )
        .unwrap();
        let reqs = srv.join().unwrap();
        assert!(reqs[0].starts_with("POST /v1/rsi/overlays/2/pin HTTP/1.1"));
        assert!(reqs[0].contains("X-Basalt-Kernel-Token: tok123"));
        assert!(reqs[1].starts_with("DELETE /v1/rsi/overlays/2/pin HTTP/1.1"));
    }

    #[test]
    fn sync_http_helper_rejects_crlf_injection_in_url_and_token() {
        assert!(probe_status_pin("http://127.0.0.1:8010/v1\r\nX-Injected: 1", "b1").is_err());
        assert!(kiln_overlay_pin_op(
            "http://127.0.0.1:8010/v1",
            1,
            "job:1",
            true,
            Some("tok\r\nX-Evil: 1"),
        )
        .is_err());
    }
}
