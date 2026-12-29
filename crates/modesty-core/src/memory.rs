use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use modesty_llm::probe::SharedProbe;

use crate::config::ModestyConfig;
use crate::side_service::{NoAnswer, SideServiceGate};

/// Longest time a turn waits for a Hindsight reflex before its first model request.
const TURN_RECALL_TIMEOUT: Duration = Duration::from_millis(400);

// ---------------------------------------------------------------------------
// Hindsight Memory Client & SOUL/MEMORY/USER Files
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct HindsightStatus {
    pub url: String,
    pub bank: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_bank: Option<String>,
    pub auto_retain: bool,
    pub healthy: bool,
    /// True when a memory service URL is configured (MOD-518 / F-01).
    /// Distinguishes "not configured" (neutral) from "configured but down".
    #[serde(default)]
    pub configured: bool,
    pub database: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct MemorySnapshot {
    pub soul: String,
    pub memory: String,
    pub user: String,
    pub data_dir: String,
    pub hindsight: HindsightStatus,
}

#[derive(Clone)]
pub struct HindsightClient {
    http: reqwest::Client,
    pub base_url: String,
    pub bank: String,
    pub shared_bank: Option<String>,
    pub auto_retain: bool,
    /// Used by [`Self::recall_for_turn`] only. An explicit recall always asks.
    turn_gate: SideServiceGate,
    /// Whether the service is healthy, and the name of its database.
    health_probe: SharedProbe<(bool, String)>,
}

pub(crate) const NO_MEMORIES_FOUND: &str = "No matching Hindsight memories found.";

impl HindsightClient {
    pub fn new(config: &ModestyConfig) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(12))
            .tcp_nodelay(true)
            .pool_max_idle_per_host(2)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        let shared_bank = config
            .hindsight_shared_bank
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        Self {
            http,
            base_url: config.hindsight_url.trim_end_matches('/').to_string(),
            bank: config.hindsight_bank.clone(),
            shared_bank,
            auto_retain: config.hindsight_auto_retain,
            turn_gate: SideServiceGate::new("hindsight"),
            health_probe: SharedProbe::new(Duration::from_millis(1500)),
        }
    }

    pub fn with_bank(&self, bank: &str) -> Self {
        let trimmed = bank.trim();
        let mut cloned = self.clone();
        if !trimmed.is_empty() {
            cloned.bank = trimmed.to_string();
        }
        cloned
    }

    /// A live check of the memory service: waits for its answer, up to 2 s.
    pub async fn status(&self) -> HindsightStatus {
        if self.base_url.is_empty() {
            return self.status_with(None);
        }
        self.status_with(self.health_probe.fresh(|| self.probe_health()).await)
    }

    /// The memory service status for clients that poll. A service that stopped answering
    /// cannot hold them up. See `BasaltClient::latest_status`.
    pub async fn latest_status(&self) -> HindsightStatus {
        if self.base_url.is_empty() {
            return self.status_with(None);
        }
        self.status_with(self.health_probe.latest(|| self.probe_health()).await)
    }

    fn status_with(&self, health: Option<(bool, String)>) -> HindsightStatus {
        let (healthy, database) = health.unwrap_or_default();
        HindsightStatus {
            url: self.base_url.clone(),
            bank: self.bank.clone(),
            shared_bank: self.shared_bank.clone(),
            auto_retain: self.auto_retain,
            healthy,
            configured: !self.base_url.is_empty(),
            database,
        }
    }

    fn probe_health(&self) -> impl Future<Output = (bool, String)> + Send + 'static {
        let request = self
            .http
            .get(format!("{}/health", self.base_url))
            .timeout(Duration::from_secs(2));
        async move {
            let Ok(resp) = request.send().await else {
                return (false, String::new());
            };
            let Ok(v) = resp.json::<Value>().await else {
                return (false, String::new());
            };
            let healthy = v.get("status").and_then(|x| x.as_str()) == Some("healthy");
            let database = v.get("database").and_then(|x| x.as_str()).unwrap_or("");
            (healthy, database.to_string())
        }
    }

    async fn recall_single_bank(
        &self,
        bank: &str,
        query: &str,
        budget: &str,
        max_tokens: u32,
    ) -> Result<Vec<String>> {
        let url = format!(
            "{}/v1/default/banks/{}/memories/recall",
            self.base_url, bank
        );
        let resp = self
            .http
            .post(&url)
            .json(&json!({
                "query": query,
                "budget": budget,
                "max_tokens": max_tokens,
            }))
            .send()
            .await
            .context("Hindsight recall request failed")?;
        if !resp.status().is_success() {
            let code = resp.status();
            let body = resp.text().await.unwrap_or_default();
            anyhow::bail!("Hindsight recall HTTP {code}: {body}");
        }
        let v: Value = resp.json().await?;
        let mut lines = Vec::new();
        if let Some(arr) = v.get("results").and_then(|x| x.as_array()) {
            for (i, item) in arr.iter().take(12).enumerate() {
                let text = item
                    .get("text")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .trim();
                if text.is_empty() {
                    continue;
                }
                let kind = item
                    .get("type")
                    .and_then(|x| x.as_str())
                    .unwrap_or("memory");
                lines.push(format!("{}. [{}] {}", i + 1, kind, text));
            }
        }
        Ok(lines)
    }

    pub async fn recall(&self, query: &str, budget: &str, max_tokens: u32) -> Result<String> {
        if self.base_url.is_empty() {
            return Ok("Hindsight memory is not configured on this workstation.".to_string());
        }
        let shared = self
            .shared_bank
            .as_deref()
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case(&self.bank));

        if let Some(shared_name) = shared {
            let half_tokens = (max_tokens / 2).max(256);
            let (priv_res, shared_res) = tokio::join!(
                self.recall_single_bank(&self.bank, query, budget, half_tokens),
                self.recall_single_bank(shared_name, query, budget, half_tokens),
            );
            let mut sections = Vec::new();
            if let Ok(lines) = &priv_res {
                if !lines.is_empty() {
                    sections.push(format!(
                        "[Private / Scope Bank: {}]\n{}",
                        self.bank,
                        lines.join("\n")
                    ));
                }
            }
            if let Ok(lines) = &shared_res {
                if !lines.is_empty() {
                    sections.push(format!(
                        "[Firm Shared Bank: {}]\n{}",
                        shared_name,
                        lines.join("\n")
                    ));
                }
            }
            if !sections.is_empty() {
                return Ok(sections.join("\n\n"));
            }
            if let (Err(e1), Err(_)) = (priv_res, shared_res) {
                return Err(e1);
            }
            return Ok(NO_MEMORIES_FOUND.to_string());
        }

        let lines = self
            .recall_single_bank(&self.bank, query, budget, max_tokens)
            .await?;
        if lines.is_empty() {
            Ok(NO_MEMORIES_FOUND.to_string())
        } else {
            Ok(lines.join("\n"))
        }
    }

    /// Recall for turn setup. Gives up after [`TURN_RECALL_TIMEOUT`], and turns skip the
    /// service after a failure until a background check gets an answer.
    pub(crate) async fn recall_for_turn(&self, query: String) -> Option<String> {
        let client = self.clone();
        self.turn_gate
            .ask(move || {
                let (client, query) = (client.clone(), query.clone());
                async move {
                    let recall = client.recall(&query, "low", 256);
                    match tokio::time::timeout(TURN_RECALL_TIMEOUT, recall).await {
                        Ok(Ok(text)) => Ok(Some(text)),
                        Ok(Err(e))
                            if e.downcast_ref::<reqwest::Error>()
                                .is_some_and(NoAnswer::caused) =>
                        {
                            Err(NoAnswer)
                        }
                        Ok(Err(_)) => Ok(None),
                        Err(_) => Err(NoAnswer),
                    }
                }
            })
            .await?
    }

    pub async fn retain(
        &self,
        content: &str,
        context: Option<&str>,
        document_id: Option<&str>,
    ) -> Result<String> {
        let url = format!("{}/v1/default/banks/{}/memories", self.base_url, self.bank);
        let mut item = json!({
            "content": content,
            "timestamp": Utc::now().to_rfc3339(),
            "tags": ["modesty"],
        });
        if let Some(ctx) = context {
            if !ctx.trim().is_empty() {
                item["context"] = json!(ctx.trim());
            }
        }
        if let Some(doc_id) = document_id {
            if !doc_id.trim().is_empty() {
                item["document_id"] = json!(doc_id.trim());
            }
        }
        let resp = self
            .http
            .post(&url)
            .json(&json!({
                "items": [item],
                "async": true,
            }))
            .send()
            .await
            .context("Hindsight retain request failed")?;
        if !resp.status().is_success() {
            let code = resp.status();
            let body = resp.text().await.unwrap_or_default();
            anyhow::bail!("Hindsight retain HTTP {code}: {body}");
        }
        Ok(format!("Retained to Hindsight bank '{}'.", self.bank))
    }

    pub async fn reflect(&self, query: &str, budget: &str) -> Result<String> {
        let url = format!("{}/v1/default/banks/{}/reflect", self.base_url, self.bank);
        let resp = self
            .http
            .post(&url)
            .json(&json!({
                "query": query,
                "budget": budget,
            }))
            .send()
            .await
            .context("Hindsight reflect request failed")?;
        if !resp.status().is_success() {
            let code = resp.status();
            let body = resp.text().await.unwrap_or_default();
            anyhow::bail!("Hindsight reflect HTTP {code}: {body}");
        }
        let v: Value = resp.json().await?;
        let text = v
            .get("text")
            .or_else(|| v.get("answer"))
            .and_then(|x| x.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| v.to_string());
        Ok(text)
    }

    /// Poll (and optionally append to) a Hindsight live session for Thoughts.
    ///
    /// Mirrors the Hermes plugin's `SessionLink`: an empty append fetches pending
    /// thoughts; `messages` appends turns first so the server can check them.
    /// Ack state is tracked per bank+session so thoughts are delivered once.
    pub async fn thoughts(
        &self,
        session_id: &str,
        messages: &[Value],
        turn_end: bool,
    ) -> Result<String> {
        if self.base_url.trim().is_empty() {
            return Ok("Hindsight memory is not configured (no HINDSIGHT_URL).".to_string());
        }
        if session_id.trim().is_empty() {
            return Ok("hindsight_thoughts: no session_id for this session.".to_string());
        }
        let key = format!("{}\0{}", self.bank, session_id);
        let (acked, initialized) = {
            let map = thought_state();
            let guard = map.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .get(&key)
                .map(|s| (s.acked, s.initialized))
                .unwrap_or((0, false))
        };
        let mut body = json!({
            "messages": messages,
            "acked_thought": acked,
        });
        if turn_end {
            body["turn_end"] = Value::Bool(true);
        }
        if !initialized {
            body["session"] = json!({
                "document_id": session_id,
                "thoughts": true,
                "document": true,
                "metadata": {"harness": "modesty", "session_id": session_id},
            });
        }
        let url = format!(
            "{}/v1/default/banks/{}/sessions/{}",
            self.base_url.trim_end_matches('/'),
            self.bank,
            session_id
        );
        let resp = self
            .http
            .post(&url)
            .json(&body)
            .send()
            .await
            .context("Hindsight thoughts request failed")?;
        let status = resp.status();
        if status.as_u16() == 404 || status.as_u16() == 405 {
            return Ok(format!(
                "Hindsight sessions not supported on this server (HTTP {}); upgrade the daemon to 1.4+ for Thoughts.",
                status
            ));
        }
        if !status.is_success() {
            let code = status;
            let body_text = resp.text().await.unwrap_or_default();
            anyhow::bail!("Hindsight thoughts HTTP {code}: {body_text}");
        }
        let v: Value = resp.json().await?;
        let thoughts = v
            .get("thoughts")
            .and_then(|t| t.as_array())
            .cloned()
            .unwrap_or_default();
        let checking = v.get("checking").and_then(|c| c.as_bool()).unwrap_or(false);
        let max_seq = thoughts
            .iter()
            .filter_map(|t| t.get("seq").and_then(|s| s.as_u64()))
            .max()
            .unwrap_or(0);
        {
            let map = thought_state();
            let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
            let entry = guard.entry(key).or_default();
            entry.initialized = true;
            entry.acked = entry.acked.max(max_seq);
        }
        if thoughts.is_empty() {
            if checking {
                return Ok(
                    "Hindsight is still checking this session; call hindsight_thoughts again for pending thoughts."
                        .to_string(),
                );
            }
            return Ok("No Hindsight thoughts pending for this session.".to_string());
        }
        let mut lines = vec![
            "# Hindsight live session".to_string(),
            "Thoughts from this project's memory about what you are doing now. Check the quoted source before acting on one."
                .to_string(),
        ];
        for t in &thoughts {
            let seq = t.get("seq").and_then(|s| s.as_u64()).unwrap_or(0);
            let number = t.get("number").and_then(|n| n.as_u64()).unwrap_or(0);
            let label = if number > 0 { number } else { seq };
            let text = t.get("text").and_then(|x| x.as_str()).unwrap_or("");
            lines.push(format!("- Hindsight thought #{}: {}", label, text));
            if let Some(src) = t.get("source") {
                let quote = src.get("quote").and_then(|q| q.as_str()).unwrap_or("");
                let doc = src
                    .get("document_id")
                    .and_then(|d| d.as_str())
                    .unwrap_or("");
                if !quote.is_empty() {
                    lines.push(format!("  Source ({}): \"{}\"", doc, quote));
                }
            }
        }
        Ok(lines.join("\n"))
    }
}

#[derive(Default)]
struct ThoughtState {
    acked: u64,
    initialized: bool,
}

fn thought_state() -> &'static Mutex<HashMap<String, ThoughtState>> {
    static STATE: OnceLock<Mutex<HashMap<String, ThoughtState>>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(HashMap::new()))
}

// ---------------------------------------------------------------------------
// Module 4: Per-Repo Rules & Progressive Skills
// ---------------------------------------------------------------------------

const MAX_REPO_RULES_BYTES: usize = 16 * 1024;

/// Walk upward from `cwd` to git root (stopping at `$HOME`), loading the first
/// `MODESTY.md`, `AGENTS.md`, or `.modesty/rules.md` found (capped at 16 KB).
/// Purely deterministic per `cwd` so Basalt's KV prefix cache remains intact.
pub fn load_repo_rules(cwd: &Path) -> Option<(PathBuf, String)> {
    let home = dirs::home_dir().map(|h| std::fs::canonicalize(&h).unwrap_or(h));
    let start = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let mut cur: Option<&Path> = Some(start.as_path());
    while let Some(dir) = cur {
        let candidates = [
            dir.join("MODESTY.md"),
            dir.join("AGENTS.md"),
            dir.join(".modesty").join("rules.md"),
        ];
        for cand in candidates {
            if cand.is_file() {
                if let Ok(raw) = std::fs::read_to_string(&cand) {
                    let trimmed = raw.trim();
                    if !trimmed.is_empty() {
                        let content = if trimmed.len() > MAX_REPO_RULES_BYTES {
                            let end = trimmed.floor_char_boundary(MAX_REPO_RULES_BYTES);
                            format!("{}\n[... truncated at 16 KB ...]", &trimmed[..end])
                        } else {
                            trimmed.to_string()
                        };
                        return Some((cand, content));
                    }
                }
            }
        }
        if dir.join(".git").exists() {
            break;
        }
        if let Some(ref h) = home {
            if dir == h.as_path() {
                break;
            }
        }
        cur = dir.parent();
    }
    None
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillEntry {
    pub name: String,
    pub description: String,
    pub path: PathBuf,
    pub dir: PathBuf,
    pub body: String,
    pub helper_files: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct SkillRegistry {
    skills: BTreeMap<String, SkillEntry>,
}

fn strip_yaml_quotes(s: &str) -> String {
    let t = s.trim();
    if t.len() >= 2
        && ((t.starts_with('"') && t.ends_with('"')) || (t.starts_with('\'') && t.ends_with('\'')))
    {
        t[1..t.len() - 1].to_string()
    } else {
        t.to_string()
    }
}

pub fn parse_skill_frontmatter(raw: &str, fallback_name: &str) -> (String, String, String) {
    let normalized = raw.replace("\r\n", "\n");
    let mut name: Option<String> = None;
    let mut description: Option<String> = None;
    let mut body = normalized.as_str();

    if let Some(after_open) = normalized.strip_prefix("---\n") {
        if let Some(close_pos) = after_open.find("\n---") {
            let fm = &after_open[..close_pos];
            let rest = &after_open[close_pos + 4..];
            body = rest.strip_prefix('\n').unwrap_or(rest);
            for line in fm.lines() {
                let l = line.trim();
                if l.is_empty() || l.starts_with('#') {
                    continue;
                }
                if let Some((k, v)) = l.split_once(':') {
                    let key = k.trim().to_ascii_lowercase();
                    let val = strip_yaml_quotes(v);
                    if !val.is_empty() {
                        match key.as_str() {
                            "name" => name = Some(val),
                            "description" => description = Some(val),
                            _ => {}
                        }
                    }
                }
            }
        }
    }

    let final_name = name.unwrap_or_else(|| fallback_name.to_string());
    let final_desc = description.unwrap_or_else(|| {
        body.lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with('#'))
            .map(|l| l.chars().take(140).collect::<String>())
            .unwrap_or_else(|| format!("Skill {final_name}"))
    });
    (final_name, final_desc, body.trim().to_string())
}

/// Render a relative path with `/` separators on every platform. Used for
/// paths shown to the model or compared as text, where Windows would otherwise
/// produce `scripts\lint.sh`. Built from components, so a Unix filename that
/// contains a backslash is left alone.
pub(crate) fn slash_path(rel: &Path) -> String {
    use std::path::Component;
    let mut out = String::new();
    for c in rel.components() {
        match c {
            Component::Prefix(p) => out.push_str(&p.as_os_str().to_string_lossy()),
            Component::RootDir => out.push('/'),
            other => {
                if !out.is_empty() && !out.ends_with('/') {
                    out.push('/');
                }
                out.push_str(&other.as_os_str().to_string_lossy());
            }
        }
    }
    out
}

fn collect_skill_helper_files(skill_dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    fn walk(base: &Path, cur: &Path, depth: usize, out: &mut Vec<String>) {
        if depth > 2 {
            return;
        }
        let Ok(entries) = std::fs::read_dir(cur) else {
            return;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                walk(base, &p, depth + 1, out);
            } else if p.is_file() {
                if let Ok(rel) = p.strip_prefix(base) {
                    let rel_s = slash_path(rel);
                    if rel_s != "SKILL.md" {
                        out.push(rel_s);
                    }
                }
            }
        }
    }
    walk(skill_dir, skill_dir, 0, &mut out);
    out.sort();
    out
}

impl SkillRegistry {
    /// Scan `<data_dir>/skills/*/SKILL.md` and `<cwd>/.modesty/skills/*/SKILL.md`.
    /// Repo-local skills override global skills of the same name.
    /// The ones that come with Modesty are there too, unless the user has one of the same name.
    pub fn scan(data_dir: &Path, cwd: &Path) -> Self {
        let mut reg = Self::default();
        reg.add_built_in(crate::widgets::GUIDE);
        reg.scan_dir(&data_dir.join("skills"));
        reg.scan_dir(&cwd.join(".modesty").join("skills"));
        reg
    }

    fn add_built_in(&mut self, raw: &str) {
        let (name, description, body) = parse_skill_frontmatter(raw, "built-in");
        self.skills.insert(
            name.clone(),
            SkillEntry {
                name,
                description,
                path: PathBuf::from("(comes with Modesty)"),
                dir: PathBuf::new(),
                body,
                helper_files: Vec::new(),
            },
        );
    }

    fn scan_dir(&mut self, root: &Path) {
        let Ok(entries) = std::fs::read_dir(root) else {
            return;
        };
        let mut dirs: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        dirs.sort();
        for dir in dirs {
            let skill_md = dir.join("SKILL.md");
            if !skill_md.is_file() {
                continue;
            }
            let Ok(raw) = std::fs::read_to_string(&skill_md) else {
                continue;
            };
            let fallback_name = dir
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "skill".to_string());
            let (name, description, body) = parse_skill_frontmatter(&raw, &fallback_name);
            let key = name.trim().to_ascii_lowercase();
            let helper_files = collect_skill_helper_files(&dir);
            self.skills.insert(
                key,
                SkillEntry {
                    name,
                    description,
                    path: skill_md,
                    dir,
                    body,
                    helper_files,
                },
            );
        }
    }

    /// Deterministic sorted 1-line catalog (`- <name>: <description>`).
    pub fn render_catalog(&self) -> String {
        let mut lines = Vec::with_capacity(self.skills.len());
        for entry in self.skills.values() {
            let desc = entry.description.replace('\n', " ");
            lines.push(format!("- {}: {}", entry.name, desc.trim()));
        }
        lines.join("\n")
    }

    pub fn get(&self, name: &str) -> Option<&SkillEntry> {
        let key = name.trim().to_ascii_lowercase();
        self.skills.get(&key)
    }

    pub fn list(&self) -> Vec<&SkillEntry> {
        self.skills.values().collect()
    }

    pub fn is_empty(&self) -> bool {
        self.skills.is_empty()
    }
}

// ---------------------------------------------------------------------------
// Module 8: Smart Output Offloading (> 6 KB or > 120 lines; higher caps for
// distilled subagent reports and explicit read_file chunks)
// ---------------------------------------------------------------------------

const OFFLOAD_MAX_BYTES: usize = 6144;
const OFFLOAD_MAX_LINES: usize = 120;
const OFFLOAD_SUBAGENT_MAX_BYTES: usize = 16_384;
const OFFLOAD_SUBAGENT_MAX_LINES: usize = 300;
const OFFLOAD_READ_FILE_MAX_BYTES: usize = 16_384;
const OFFLOAD_READ_FILE_MAX_LINES: usize = 250;
const OFFLOAD_HEAD_LINES: usize = 45;
const OFFLOAD_TAIL_LINES: usize = 20;
const SCRATCH_RETENTION_SECS: u64 = 7 * 24 * 60 * 60;
const SCRATCH_MAX_TOTAL_BYTES: u64 = 150 * 1024 * 1024;
const SCRATCH_GC_INTERVAL_SECS: u64 = 10 * 60;
/// Unix-epoch seconds of the last scratch GC sweep; throttles recursive GC so it runs at
/// most once every 10 minutes and never adds latency to every offload.
static LAST_SCRATCH_GC_EPOCH_SECS: AtomicU64 = AtomicU64::new(0);

fn offload_thresholds_for_tool(tool_name: &str) -> (usize, usize) {
    match tool_name {
        // Subagent wait/spawn/inspect outputs are already distilled specialist reports;
        // keep typical structured reports inline (<= 16 KB / 300 lines) while offloading
        // oversized outputs to scratch.
        "subagent" => (OFFLOAD_SUBAGENT_MAX_BYTES, OFFLOAD_SUBAGENT_MAX_LINES),
        // read_file default limit is 200 lines; keep normal 200-line source reads (including
        // scratch paging) inline (<= 16 KB / 250 lines) while offloading oversized chunks.
        "read_file" => (OFFLOAD_READ_FILE_MAX_BYTES, OFFLOAD_READ_FILE_MAX_LINES),
        _ => (OFFLOAD_MAX_BYTES, OFFLOAD_MAX_LINES),
    }
}

fn sanitize_filename_token(raw: &str, max_len: usize) -> String {
    let mut out = String::with_capacity(raw.len().min(max_len));
    for c in raw.chars() {
        if out.len() >= max_len {
            break;
        }
        if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
            out.push(c);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        "x".to_string()
    } else {
        out
    }
}

struct ScratchFileMeta {
    path: PathBuf,
    size: u64,
    mtime: SystemTime,
}

const SCRATCH_WALK_MAX_DEPTH: usize = 16;

fn collect_scratch_entries(
    dir: &Path,
    depth: usize,
    files: &mut Vec<ScratchFileMeta>,
    subdirs: &mut Vec<PathBuf>,
) {
    if depth > SCRATCH_WALK_MAX_DEPTH {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        // symlink_metadata does not follow symlinks, so we never traverse or delete targets
        // outside the scratch tree.
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        let ft = meta.file_type();
        if ft.is_dir() {
            subdirs.push(path.clone());
            collect_scratch_entries(&path, depth + 1, files, subdirs);
        } else if ft.is_file() {
            let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            files.push(ScratchFileMeta {
                path,
                size: meta.len(),
                mtime,
            });
        }
    }
}

fn prune_empty_scratch_dirs(subdirs: &mut [PathBuf]) {
    // Deepest directories first so nested empty trees collapse cleanly in one pass.
    subdirs.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
    for dir in subdirs.iter() {
        let _ = std::fs::remove_dir(dir);
    }
}

/// Recursively prune `<data_dir>/scratch/`:
/// 1. delete every regular file older than `max_age_secs`;
/// 2. if remaining bytes still exceed `max_total_bytes`, delete oldest files first until
///    the tree is under budget;
/// 3. remove empty subdirectories (including nested dirs such as `kv_viz/`).
///
/// Returns `(removed_files, remaining_bytes)`. Best-effort and never follows symlinks.
pub fn prune_scratch_dir(data_dir: &Path, max_age_secs: u64, max_total_bytes: u64) -> (usize, u64) {
    let scratch_dir = data_dir.join("scratch");
    if !scratch_dir.is_dir() {
        return (0, 0);
    }
    let now = SystemTime::now();
    let mut files = Vec::new();
    let mut subdirs = Vec::new();
    collect_scratch_entries(&scratch_dir, 0, &mut files, &mut subdirs);

    let mut removed = 0usize;
    let mut remaining: Vec<ScratchFileMeta> = Vec::with_capacity(files.len());
    for f in files {
        let expired = match now.duration_since(f.mtime) {
            Ok(age) => age.as_secs() > max_age_secs,
            Err(_) => false,
        };
        if expired && std::fs::remove_file(&f.path).is_ok() {
            removed += 1;
            continue;
        }
        remaining.push(f);
    }

    let mut total: u64 = remaining.iter().map(|f| f.size).sum();
    if total > max_total_bytes {
        remaining.sort_by_key(|a| a.mtime);
        for f in remaining.iter() {
            if total <= max_total_bytes {
                break;
            }
            if std::fs::remove_file(&f.path).is_ok() {
                removed += 1;
                total = total.saturating_sub(f.size);
            }
        }
    }

    prune_empty_scratch_dirs(&mut subdirs);
    (removed, total)
}

fn maybe_prune_scratch_dir(data_dir: &Path) {
    let now_secs = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let last = LAST_SCRATCH_GC_EPOCH_SECS.load(Ordering::Relaxed);
    if last != 0 && now_secs.saturating_sub(last) < SCRATCH_GC_INTERVAL_SECS {
        return;
    }
    if LAST_SCRATCH_GC_EPOCH_SECS
        .compare_exchange(last, now_secs, Ordering::AcqRel, Ordering::Relaxed)
        .is_err()
    {
        return;
    }
    let _ = prune_scratch_dir(data_dir, SCRATCH_RETENTION_SECS, SCRATCH_MAX_TOTAL_BYTES);
}

pub(crate) fn set_mode_0600(#[allow(unused_variables)] path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
}

/// Offload oversized tool output (> 6144 bytes or > 120 lines) to `<data_dir>/scratch/` (`0o600`),
/// running the rate-limited recursive scratch GC, and returning a compact head+tail preview
/// pointing to disk. If the scratch write fails, returns a bounded truncation notice inline
/// (never a fabricated file path).
pub fn offload_large_tool_output(
    data_dir: &Path,
    session_id: &str,
    tool_name: &str,
    scrubbed_output: &str,
) -> String {
    let total_bytes = scrubbed_output.len();
    let lines: Vec<&str> = scrubbed_output.lines().collect();
    let total_lines = lines.len();
    let (max_bytes, max_lines) = offload_thresholds_for_tool(tool_name);
    if total_bytes <= max_bytes && total_lines <= max_lines {
        return scrubbed_output.to_string();
    }

    maybe_prune_scratch_dir(data_dir);

    let scratch_dir = data_dir.join("scratch");
    let sess8 = sanitize_filename_token(session_id, 8);
    let tool_tok = sanitize_filename_token(tool_name, 24);
    let short_uuid = &Uuid::new_v4().to_string()[..8];
    let file_path = scratch_dir.join(format!("{sess8}_{tool_tok}_{short_uuid}.txt"));
    let write_result = std::fs::create_dir_all(&scratch_dir)
        .and_then(|_| std::fs::write(&file_path, scrubbed_output));
    let offload_error = match write_result {
        Ok(()) => {
            set_mode_0600(&file_path);
            None
        }
        Err(e) => Some(e.to_string()),
    };

    let kb = total_bytes as f64 / 1024.0;
    let build_preview = |compact_head: &str, compact_tail: &str, notice: String| {
        format!("{compact_head}\n{notice}\n{compact_tail}")
    };
    let (head, tail) = if total_lines > OFFLOAD_HEAD_LINES + OFFLOAD_TAIL_LINES {
        let head = lines[..OFFLOAD_HEAD_LINES]
            .iter()
            .map(|l| {
                if l.len() > 400 {
                    let e = l.floor_char_boundary(400);
                    format!("{}...", &l[..e])
                } else {
                    (*l).to_string()
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        let tail = lines[total_lines - OFFLOAD_TAIL_LINES..]
            .iter()
            .map(|l| {
                if l.len() > 400 {
                    let e = l.floor_char_boundary(400);
                    format!("{}...", &l[..e])
                } else {
                    (*l).to_string()
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        (head, tail)
    } else {
        // Few very long lines (e.g. minified JSON > 6 KB)
        let head_end = scrubbed_output.floor_char_boundary(2800.min(total_bytes));
        let tail_start = scrubbed_output.ceil_char_boundary(total_bytes.saturating_sub(1000));
        (
            scrubbed_output[..head_end].to_string(),
            scrubbed_output[tail_start..].to_string(),
        )
    };

    match offload_error {
        None => {
            let label = if total_lines > OFFLOAD_HEAD_LINES + OFFLOAD_TAIL_LINES {
                format!(
                    "[... {} lines / {kb:.1} KB offloaded to {} — use read_file or search_files to inspect specific lines ...]",
                    total_lines - OFFLOAD_HEAD_LINES - OFFLOAD_TAIL_LINES,
                    file_path.display()
                )
            } else {
                format!(
                    "[... {total_lines} lines / {kb:.1} KB offloaded to {} — use read_file or search_files to inspect specific lines ...]",
                    file_path.display()
                )
            };
            build_preview(&head, &tail, label)
        }
        Some(err) => {
            let label = format!(
                "[... {total_lines} lines / {kb:.1} KB truncated inline — scratch offload write failed: {err} ...]"
            );
            build_preview(&head, &tail, label)
        }
    }
}

pub(crate) fn format_loaded_skill(reg: &SkillRegistry, name: &str) -> (bool, String) {
    if let Some(entry) = reg.get(name) {
        let mut out = format!(
            "# Skill: {}\nPath: {}\n\n{}",
            entry.name,
            entry.path.display(),
            entry.body
        );
        if !entry.helper_files.is_empty() {
            out.push_str("\n\n## Helper Files\n");
            for rel in &entry.helper_files {
                let full = entry.dir.join(rel);
                out.push_str(&format!("- {} ({})\n", rel, full.display()));
            }
        }
        (true, out)
    } else {
        let available: Vec<&str> = reg.list().into_iter().map(|s| s.name.as_str()).collect();
        if available.is_empty() {
            (
                false,
                format!("Skill '{name}' not found (no skills installed)."),
            )
        } else {
            (
                false,
                format!(
                    "Skill '{name}' not found. Available skills: {}",
                    available.join(", ")
                ),
            )
        }
    }
}

#[cfg(test)]
mod scratch_gc_tests {
    use super::*;
    use std::fs::File;

    fn write_aged(path: &Path, bytes: &[u8], age_secs: u64) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, bytes).unwrap();
        let when = SystemTime::now() - Duration::from_secs(age_secs);
        let f = File::options().write(true).open(path).unwrap();
        f.set_modified(when).unwrap();
    }

    #[test]
    fn prune_scratch_dir_is_recursive_prunes_age_and_empty_subdirs() {
        let tmp = tempfile::tempdir().unwrap();
        let scratch = tmp.path().join("scratch");
        // Old top-level + old nested files in kv_viz/ should be deleted.
        write_aged(&scratch.join("old-top.txt"), b"old", 8 * 24 * 3600);
        write_aged(
            &scratch.join("kv_viz").join("old-viz.dat"),
            b"oldviz",
            8 * 24 * 3600,
        );
        // Fresh nested file stays alive (and keeps its directory).
        write_aged(&scratch.join("kv_viz").join("fresh.dat"), b"fresh", 60);
        // Fresh file in a directory whose only other file is old -> that old file is removed
        // and the now-empty directory collapses.
        write_aged(
            &scratch.join("stale-dir").join("only.bin"),
            b"1234",
            9 * 24 * 3600,
        );

        let (removed, remaining) = prune_scratch_dir(tmp.path(), 7 * 24 * 3600, 150 * 1024 * 1024);
        assert_eq!(removed, 3);
        assert_eq!(remaining, 5);
        assert!(!scratch.join("old-top.txt").exists());
        assert!(!scratch.join("kv_viz").join("old-viz.dat").exists());
        assert!(scratch.join("kv_viz").join("fresh.dat").exists());
        assert!(!scratch.join("stale-dir").exists());
    }

    #[test]
    fn prune_scratch_dir_enforces_total_byte_budget_oldest_first() {
        let tmp = tempfile::tempdir().unwrap();
        let scratch = tmp.path().join("scratch");
        // Three fresh 1000-byte files with distinct mtimes; budget 1500 keeps newest only.
        write_aged(
            &scratch.join("nested").join("a-oldest.bin"),
            &[b'a'; 1000],
            300,
        );
        write_aged(&scratch.join("b-middle.bin"), &[b'b'; 1000], 200);
        write_aged(&scratch.join("c-newest.bin"), &[b'c'; 1000], 100);

        let (removed, remaining) = prune_scratch_dir(tmp.path(), 7 * 24 * 3600, 1500);
        assert_eq!(removed, 2);
        assert_eq!(remaining, 1000);
        assert!(scratch.join("c-newest.bin").exists());
        assert!(!scratch.join("b-middle.bin").exists());
        assert!(!scratch.join("nested").exists());
    }

    #[test]
    fn offload_runs_recursive_gc_and_failure_returns_truncation_notice() {
        let tmp = tempfile::tempdir().unwrap();
        let scratch = tmp.path().join("scratch");
        write_aged(
            &scratch.join("kv_viz").join("old.bin"),
            b"old",
            8 * 24 * 3600,
        );
        LAST_SCRATCH_GC_EPOCH_SECS.store(0, Ordering::Relaxed);

        let big = "line\n".repeat(400);
        let out = offload_large_tool_output(tmp.path(), "sess-12345678", "terminal", &big);
        assert!(out.contains("offloaded to"), "unexpected output: {out}");
        assert!(
            !scratch.join("kv_viz").exists(),
            "old nested scratch files must be GC'd"
        );

        // Force a write failure: make <data_dir>/scratch a regular file so create_dir_all fails.
        let bad = tempfile::tempdir().unwrap();
        std::fs::write(bad.path().join("scratch"), b"not a directory").unwrap();
        LAST_SCRATCH_GC_EPOCH_SECS.store(0, Ordering::Relaxed);
        let out = offload_large_tool_output(bad.path(), "sess-12345678", "terminal", &big);
        assert!(
            out.contains("scratch offload write failed"),
            "expected failure notice, got: {out}"
        );
        assert!(
            !out.contains("offloaded to"),
            "must not claim a file exists: {out}"
        );
        assert!(
            !out.contains("sess-12345678_terminal_"),
            "must not report a fabricated scratch path: {out}"
        );
    }
}
