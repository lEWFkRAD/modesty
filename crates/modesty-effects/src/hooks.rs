//! Deterministic lifecycle HookEngine with workspace confinement and repo trust pinning.

use crate::audit::sha256_hex;
use crate::diff::write_file_atomic;
use crate::shell::{build_shell_command, kill_process_tree};
use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::RwLock;
use std::time::Duration;
use tokio::io::AsyncWriteExt;

// ---------------------------------------------------------------------------
// Module 5: Deterministic Lifecycle HookEngine
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub enum HookEvent {
    #[serde(alias = "pre_tool_use")]
    PreToolUse,
    #[serde(alias = "post_tool_use")]
    PostToolUse,
    #[serde(alias = "stop")]
    Stop,
    #[serde(alias = "session_start")]
    SessionStart,
}

impl HookEvent {
    pub fn as_str(&self) -> &'static str {
        match self {
            HookEvent::PreToolUse => "PreToolUse",
            HookEvent::PostToolUse => "PostToolUse",
            HookEvent::Stop => "Stop",
            HookEvent::SessionStart => "SessionStart",
        }
    }
}

fn default_hook_tool_match() -> String {
    "*".to_string()
}

fn default_hook_timeout_secs() -> u64 {
    10
}

fn default_hook_enabled() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HookDef {
    pub event: HookEvent,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default = "default_hook_tool_match")]
    pub tool_match: String,
    #[serde(default)]
    pub path_glob: Option<String>,
    pub command: String,
    #[serde(default = "default_hook_timeout_secs")]
    pub timeout_secs: u64,
    #[serde(default = "default_hook_enabled")]
    pub enabled: bool,
    /// Shell that runs `command`. Unset = the platform shell (`sh` on Unix,
    /// PowerShell on Windows). Hooks written in sh syntax should set
    /// `shell = "sh"`: on Windows that runs Git for Windows' `sh.exe`, since
    /// PowerShell cannot parse sh (`echo x >&2; exit 2` exits 1, not 2).
    #[serde(default)]
    pub shell: Option<HookShell>,
    /// PreToolUse only. By default only exit code 2 blocks. With
    /// `fail_closed = true` the tool call is also blocked when the hook cannot
    /// start, times out, or exits with any other non-zero code.
    #[serde(default)]
    pub fail_closed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HookShell {
    Sh,
    Powershell,
    Cmd,
}

/// Build the process for a hook command under its configured shell.
fn build_hook_command(command: &str, shell: Option<HookShell>) -> Result<tokio::process::Command> {
    match shell {
        None => Ok(build_shell_command(command)),
        #[cfg(unix)]
        Some(HookShell::Sh) => Ok(build_shell_command(command)),
        #[cfg(windows)]
        Some(HookShell::Sh) => {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            let sh = find_git_sh().ok_or_else(|| {
                anyhow!("hook shell \"sh\" needs Git for Windows; sh.exe was not found")
            })?;
            let mut cmd = tokio::process::Command::new(sh);
            cmd.arg("-c").arg(command).creation_flags(CREATE_NO_WINDOW);
            Ok(cmd)
        }
        #[cfg(windows)]
        Some(HookShell::Powershell) => Ok(build_shell_command(command)),
        #[cfg(unix)]
        Some(HookShell::Powershell) => {
            let mut cmd = tokio::process::Command::new("pwsh");
            cmd.args(["-NoProfile", "-NonInteractive", "-Command", command])
                .process_group(0);
            Ok(cmd)
        }
        #[cfg(windows)]
        Some(HookShell::Cmd) => {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            let mut cmd = tokio::process::Command::new("cmd.exe");
            cmd.args(["/D", "/S", "/C", command])
                .creation_flags(CREATE_NO_WINDOW);
            Ok(cmd)
        }
        #[cfg(unix)]
        Some(HookShell::Cmd) => Err(anyhow!("hook shell \"cmd\" is only available on Windows")),
    }
}

/// Locate Git for Windows' `sh.exe`: next to the `git.exe` on PATH
/// (`<root>\cmd\git.exe` -> `<root>\bin\sh.exe`), then the standard install
/// folders. A bare `sh.exe` on PATH is deliberately not trusted.
#[cfg(windows)]
fn find_git_sh() -> Option<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            if dir.join("git.exe").is_file() {
                if let Some(root) = dir.parent() {
                    roots.push(root.to_path_buf());
                }
            }
        }
    }
    for (var, sub) in [
        ("ProgramFiles", "Git"),
        ("ProgramW6432", "Git"),
        ("LOCALAPPDATA", "Programs\\Git"),
    ] {
        if let Some(base) = std::env::var_os(var) {
            roots.push(PathBuf::from(base).join(sub));
        }
    }
    roots
        .into_iter()
        .flat_map(|r| {
            [
                r.join("bin").join("sh.exe"),
                r.join("usr").join("bin").join("sh.exe"),
            ]
        })
        .find(|p| p.is_file())
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct HooksFile {
    #[serde(default, alias = "hook")]
    hooks: Vec<HookDef>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct HookResult {
    pub blocked: bool,
    pub feedback: String,
    pub hooks_run: usize,
}

pub(crate) struct HookAuditEntry {
    pub(crate) kind: String,
    pub(crate) summary: String,
    pub(crate) decision: String,
    pub(crate) ok: bool,
    pub(crate) output: String,
}

/// Block a tool call because a `fail_closed` PreToolUse hook did not run cleanly.
fn block_fail_closed(
    result: &mut HookResult,
    feedback: &mut Vec<String>,
    audits: &mut Vec<HookAuditEntry>,
    hook_label: &str,
    tool_name: &str,
    why: &str,
) {
    let reason = format!("blocked by fail_closed PreToolUse hook '{hook_label}': {why}");
    result.blocked = true;
    feedback.push(reason.clone());
    audits.push(HookAuditEntry {
        kind: "hook_pretooluse".to_string(),
        summary: format!("PreToolUse [{hook_label}] blocked {tool_name} (fail_closed)"),
        decision: "hook_block".to_string(),
        ok: false,
        output: reason,
    });
}

pub struct HookEngine {
    data_dir: Option<PathBuf>,
    repo_dir: RwLock<Option<PathBuf>>,
}

/// Iterative wildcard matcher supporting `*` (any sequence of chars) and `?` (single char).
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti: usize = 0;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            pi += 1;
            star_ti = ti;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn hook_tool_matches(tool_match: &str, tool_name: &str) -> bool {
    let trimmed = tool_match.trim();
    if trimmed.is_empty() || trimmed == "*" {
        return true;
    }
    trimmed
        .split('|')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .any(|part| glob_match(part, tool_name))
}

fn hook_path_matches(path_glob: Option<&str>, target_path: Option<&str>) -> bool {
    let Some(glob) = path_glob.map(str::trim).filter(|g| !g.is_empty()) else {
        return true;
    };
    let Some(path) = target_path.map(str::trim).filter(|p| !p.is_empty()) else {
        return false;
    };
    glob_match(glob, path)
}

/// Fail-closed check: returns `true` ONLY when `allowed_workspaces` is non-empty
/// AND `repo_dir` canonicalizes inside one of the canonicalized allowed workspaces.
fn repo_dir_allowed(repo_dir: &Path, allowed_workspaces: &[String]) -> bool {
    if allowed_workspaces.is_empty() {
        return false;
    }
    let Ok(canon_repo) = fs::canonicalize(repo_dir) else {
        return false;
    };
    allowed_workspaces.iter().any(|ws| {
        let Ok(canon_ws) = fs::canonicalize(Path::new(ws)) else {
            return false;
        };
        canon_repo.starts_with(&canon_ws) || canon_repo == canon_ws
    })
}

const TRUSTED_HOOKS_FILENAME: &str = "trusted_hooks.json";

/// Pin `<repo_dir>/.modesty/hooks.toml` in `<data_dir>/trusted_hooks.json` by recording
/// `canonical_repo_path -> sha256(hooks.toml)` so repo-local hooks are allowed to load.
pub fn trust_repo_hooks(data_dir: &Path, repo_dir: &Path) -> Result<String> {
    let canon_repo = fs::canonicalize(repo_dir)
        .with_context(|| format!("canonicalizing repo_dir {:?}", repo_dir))?;
    let hooks_path = canon_repo.join(".modesty").join("hooks.toml");
    let canon_hooks = fs::canonicalize(&hooks_path)
        .with_context(|| format!("canonicalizing repo hooks file {:?}", hooks_path))?;
    if !canon_hooks.starts_with(&canon_repo) {
        return Err(anyhow!(
            "repo hooks path escapes repository root: {:?}",
            canon_hooks
        ));
    }
    let raw = fs::read(&canon_hooks)
        .with_context(|| format!("reading repo hooks file {:?}", canon_hooks))?;
    let digest = sha256_hex(&raw);

    fs::create_dir_all(data_dir)?;
    let trust_file = data_dir.join(TRUSTED_HOOKS_FILENAME);
    let mut pins: BTreeMap<String, String> = fs::read_to_string(&trust_file)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    pins.insert(canon_repo.to_string_lossy().to_string(), digest.clone());
    let encoded = serde_json::to_string_pretty(&pins)?;
    write_file_atomic(&trust_file, encoded.as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&trust_file, fs::Permissions::from_mode(0o600));
    }
    Ok(digest)
}

/// Verify the SHA-256 trust pin on `.modesty/hooks.toml` and parse hooks directly from
/// the SAME read bytes (eliminating the verify-then-reopen TOCTOU race).
fn load_verified_repo_hooks(
    data_dir: Option<&Path>,
    repo_dir: &Path,
    hooks_path: &Path,
) -> Vec<HookDef> {
    let Some(dd) = data_dir else {
        return Vec::new();
    };
    let Ok(canon_repo) = fs::canonicalize(repo_dir) else {
        return Vec::new();
    };
    let Ok(canon_hooks) = fs::canonicalize(hooks_path) else {
        return Vec::new();
    };
    if !canon_hooks.starts_with(&canon_repo) {
        return Vec::new();
    }
    let trust_file = dd.join(TRUSTED_HOOKS_FILENAME);
    let Ok(raw_trust) = fs::read_to_string(&trust_file) else {
        return Vec::new();
    };
    let Ok(pins) = serde_json::from_str::<HashMap<String, String>>(&raw_trust) else {
        return Vec::new();
    };
    let repo_key = canon_repo.to_string_lossy();
    let Some(expected_hash) = pins.get(repo_key.as_ref()) else {
        return Vec::new();
    };
    let Ok(raw_hooks) = fs::read(&canon_hooks) else {
        return Vec::new();
    };
    let actual_hash = sha256_hex(&raw_hooks);
    if !expected_hash.eq_ignore_ascii_case(&actual_hash) {
        return Vec::new();
    }
    let Ok(text) = String::from_utf8(raw_hooks) else {
        return Vec::new();
    };
    match toml::from_str::<HooksFile>(&text) {
        Ok(file) => file.hooks.into_iter().filter(|h| h.enabled).collect(),
        Err(_) => Vec::new(),
    }
}

/// A missing file means no hooks. A file that exists but cannot be read or
/// parsed is an error, so callers can fail closed instead of silently running
/// without the hooks it defines.
fn load_hooks_from_file(path: &Path) -> std::result::Result<Vec<HookDef>, String> {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("{} could not be read: {e}", path.display())),
    };
    toml::from_str::<HooksFile>(&raw)
        .map(|file| file.hooks.into_iter().filter(|h| h.enabled).collect())
        .map_err(|e| format!("{} is invalid: {e}", path.display()))
}

fn cap_bytes_utf8(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let idx = s.floor_char_boundary(max_bytes);
    format!("{}...[truncated]", &s[..idx])
}

impl HookEngine {
    pub fn new(data_dir: Option<PathBuf>) -> Self {
        Self {
            data_dir,
            repo_dir: RwLock::new(None),
        }
    }

    pub fn set_repo_dir(&self, repo_dir: Option<PathBuf>) {
        *self.repo_dir.write().unwrap_or_else(|e| e.into_inner()) = repo_dir;
    }

    pub fn load_hooks(&self, allowed_workspaces: &[String]) -> Vec<HookDef> {
        self.load_hooks_checked(allowed_workspaces).0
    }

    /// Hooks plus the load error for the global `hooks.toml`, if it is broken.
    fn load_hooks_checked(&self, allowed_workspaces: &[String]) -> (Vec<HookDef>, Option<String>) {
        let mut all = Vec::new();
        let mut load_error = None;
        if let Some(ref dd) = self.data_dir {
            match load_hooks_from_file(&dd.join("hooks.toml")) {
                Ok(hooks) => all.extend(hooks),
                Err(e) => load_error = Some(e),
            }
        }
        let repo_opt = self
            .repo_dir
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(ref rd) = repo_opt {
            let repo_hooks = rd.join(".modesty").join("hooks.toml");
            if repo_dir_allowed(rd, allowed_workspaces) {
                all.extend(load_verified_repo_hooks(
                    self.data_dir.as_deref(),
                    rd,
                    &repo_hooks,
                ));
            }
        }
        (all, load_error)
    }

    pub(crate) async fn execute(
        &self,
        event: HookEvent,
        tool_name: &str,
        target_path: Option<&str>,
        scope: Option<&str>,
        payload: &serde_json::Value,
        allowed_workspaces: &[String],
    ) -> (HookResult, Vec<HookAuditEntry>) {
        const MAX_FEEDBACK_BYTES: usize = 2048;

        let mut result = HookResult::default();
        let mut audits: Vec<HookAuditEntry> = Vec::new();
        let mut feedback_parts: Vec<String> = Vec::new();

        let (hooks, load_error) = self.load_hooks_checked(allowed_workspaces);
        if let Some(err) = load_error {
            let pre = event == HookEvent::PreToolUse;
            audits.push(HookAuditEntry {
                kind: format!("hook_{}", event.as_str().to_ascii_lowercase()),
                summary: format!("{} on {}: hooks.toml invalid", event.as_str(), tool_name),
                decision: if pre { "hook_block" } else { "hook_error" }.to_string(),
                ok: false,
                output: err.clone(),
            });
            if pre {
                // A broken hooks.toml may be hiding a blocking hook: fail closed.
                result.blocked = true;
                result.feedback = format!("{err}; PreToolUse hooks fail closed until it is fixed");
                return (result, audits);
            }
        }
        let matching: Vec<HookDef> = hooks
            .into_iter()
            .filter(|h| {
                h.event == event
                    && hook_tool_matches(&h.tool_match, tool_name)
                    && hook_path_matches(h.path_glob.as_deref(), target_path)
            })
            .collect();
        let stdin_bytes = serde_json::to_vec(payload).unwrap_or_else(|_| b"{}".to_vec());

        for hook in matching {
            result.hooks_run += 1;
            let hook_label = hook
                .name
                .clone()
                .filter(|n| !n.trim().is_empty())
                .unwrap_or_else(|| hook.command.chars().take(48).collect());
            let timeout_secs = if hook.timeout_secs == 0 {
                10
            } else {
                hook.timeout_secs.min(30)
            };

            let fail_closed = event == HookEvent::PreToolUse && hook.fail_closed;
            let spawned = build_hook_command(&hook.command, hook.shell).and_then(|mut cmd| {
                cmd.env("MODESTY_HOOK_EVENT", event.as_str())
                    .env("MODESTY_HOOK_TOOL", tool_name)
                    .env("MODESTY_HOOK_PATH", target_path.unwrap_or(""))
                    .env("MODESTY_HOOK_SCOPE", scope.unwrap_or(""))
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .kill_on_drop(true);
                Ok(cmd.spawn()?)
            });

            let run_outcome = match spawned {
                Ok(mut child) => {
                    use tokio::io::AsyncReadExt;
                    const MAX_HOOK_CAPTURE_BYTES: usize = 64 * 1024;
                    struct HookPgGuard(Option<u32>);
                    impl Drop for HookPgGuard {
                        fn drop(&mut self) {
                            if let Some(pid) = self.0.take() {
                                kill_process_tree(pid);
                            }
                        }
                    }
                    let mut pg_guard = HookPgGuard(child.id());
                    let stdin_opt = child.stdin.take();
                    let stdout_pipe = child.stdout.take();
                    let stderr_pipe = child.stderr.take();
                    let payload_bytes = stdin_bytes.clone();
                    async fn read_hook_pipe<R: tokio::io::AsyncRead + Unpin>(
                        mut r: Option<R>,
                        cap: usize,
                    ) -> Vec<u8> {
                        let mut out = Vec::new();
                        let Some(reader) = r.as_mut() else {
                            return out;
                        };
                        let mut buf = [0u8; 4096];
                        loop {
                            match reader.read(&mut buf).await {
                                Ok(0) | Err(_) => break,
                                Ok(n) => {
                                    if out.len() < cap {
                                        let take = n.min(cap - out.len());
                                        out.extend_from_slice(&buf[..take]);
                                    }
                                }
                            }
                        }
                        out
                    }
                    let io_fut = async {
                        let write_fut = async move {
                            if let Some(mut stdin) = stdin_opt {
                                let _ = stdin.write_all(&payload_bytes).await;
                                let _ = stdin.shutdown().await;
                            }
                        };
                        let (_, status_res, stdout, stderr) = tokio::join!(
                            write_fut,
                            child.wait(),
                            read_hook_pipe(stdout_pipe, MAX_HOOK_CAPTURE_BYTES),
                            read_hook_pipe(stderr_pipe, MAX_HOOK_CAPTURE_BYTES),
                        );
                        status_res.map(|status| std::process::Output {
                            status,
                            stdout,
                            stderr,
                        })
                    };
                    let res = tokio::time::timeout(Duration::from_secs(timeout_secs), io_fut).await;
                    if res.is_ok() {
                        pg_guard.0 = None;
                    } else {
                        drop(pg_guard);
                        let _ = child.kill().await;
                        let _ = child.wait().await;
                    }
                    res
                }
                Err(e) => {
                    audits.push(HookAuditEntry {
                        kind: format!("hook_{}", event.as_str().to_ascii_lowercase()),
                        summary: format!("{} [{}] on {}", event.as_str(), hook_label, tool_name),
                        decision: "hook_spawn_error".to_string(),
                        ok: false,
                        output: format!("{e:#}"),
                    });
                    if fail_closed {
                        let why = format!("could not start: {e:#}");
                        block_fail_closed(
                            &mut result,
                            &mut feedback_parts,
                            &mut audits,
                            &hook_label,
                            tool_name,
                            &why,
                        );
                        break;
                    }
                    continue;
                }
            };

            match run_outcome {
                Ok(Ok(output)) => {
                    let code = output.status.code().unwrap_or(-1);
                    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
                    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                    let combined = match (stdout.is_empty(), stderr.is_empty()) {
                        (false, false) => format!("{}\n{}", stdout, stderr),
                        (false, true) => stdout.clone(),
                        (true, false) => stderr.clone(),
                        (true, true) => String::new(),
                    };

                    match event {
                        HookEvent::PreToolUse => {
                            if code == 2 {
                                let reason = if !stderr.is_empty() {
                                    stderr
                                } else if !stdout.is_empty() {
                                    stdout
                                } else {
                                    format!("blocked by PreToolUse hook '{}'", hook_label)
                                };
                                result.blocked = true;
                                feedback_parts.push(reason.clone());
                                audits.push(HookAuditEntry {
                                    kind: "hook_pretooluse".to_string(),
                                    summary: format!(
                                        "PreToolUse [{}] blocked {}",
                                        hook_label, tool_name
                                    ),
                                    decision: "hook_block".to_string(),
                                    ok: false,
                                    output: reason,
                                });
                                break;
                            } else if code == 0 {
                                if !stdout.is_empty() {
                                    feedback_parts.push(stdout.clone());
                                }
                                audits.push(HookAuditEntry {
                                    kind: "hook_pretooluse".to_string(),
                                    summary: format!(
                                        "PreToolUse [{}] allowed {}",
                                        hook_label, tool_name
                                    ),
                                    decision: "hook_allow".to_string(),
                                    ok: true,
                                    output: combined,
                                });
                            } else {
                                audits.push(HookAuditEntry {
                                    kind: "hook_pretooluse".to_string(),
                                    summary: format!(
                                        "PreToolUse [{}] exited {} on {}",
                                        hook_label, code, tool_name
                                    ),
                                    decision: "hook_error".to_string(),
                                    ok: false,
                                    output: combined,
                                });
                                if fail_closed {
                                    let why = format!("exited {code}");
                                    block_fail_closed(
                                        &mut result,
                                        &mut feedback_parts,
                                        &mut audits,
                                        &hook_label,
                                        tool_name,
                                        &why,
                                    );
                                    break;
                                }
                            }
                        }
                        HookEvent::PostToolUse | HookEvent::Stop | HookEvent::SessionStart => {
                            if !combined.is_empty() {
                                feedback_parts.push(combined.clone());
                            }
                            audits.push(HookAuditEntry {
                                kind: format!("hook_{}", event.as_str().to_ascii_lowercase()),
                                summary: format!(
                                    "{} [{}] on {} (exit={})",
                                    event.as_str(),
                                    hook_label,
                                    tool_name,
                                    code
                                ),
                                decision: if code == 0 {
                                    "hook_ok".to_string()
                                } else {
                                    "hook_nonzero".to_string()
                                },
                                ok: code == 0,
                                output: combined,
                            });
                        }
                    }
                }
                Ok(Err(e)) => {
                    audits.push(HookAuditEntry {
                        kind: format!("hook_{}", event.as_str().to_ascii_lowercase()),
                        summary: format!(
                            "{} [{}] io error on {}",
                            event.as_str(),
                            hook_label,
                            tool_name
                        ),
                        decision: "hook_error".to_string(),
                        ok: false,
                        output: e.to_string(),
                    });
                    if fail_closed {
                        let why = format!("io error: {e}");
                        block_fail_closed(
                            &mut result,
                            &mut feedback_parts,
                            &mut audits,
                            &hook_label,
                            tool_name,
                            &why,
                        );
                        break;
                    }
                }
                Err(_) => {
                    let msg = format!("hook '{}' timed out after {}s", hook_label, timeout_secs);
                    audits.push(HookAuditEntry {
                        kind: format!("hook_{}", event.as_str().to_ascii_lowercase()),
                        summary: format!(
                            "{} [{}] timeout on {}",
                            event.as_str(),
                            hook_label,
                            tool_name
                        ),
                        decision: "hook_timeout".to_string(),
                        ok: false,
                        output: msg,
                    });
                    if fail_closed {
                        let why = format!("timed out after {timeout_secs}s");
                        block_fail_closed(
                            &mut result,
                            &mut feedback_parts,
                            &mut audits,
                            &hook_label,
                            tool_name,
                            &why,
                        );
                        break;
                    }
                }
            }
        }

        if !feedback_parts.is_empty() {
            let joined = feedback_parts.join("\n");
            result.feedback = cap_bytes_utf8(&joined, MAX_FEEDBACK_BYTES);
        }

        (result, audits)
    }
}
