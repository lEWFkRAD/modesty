use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use modesty_effects::EffectRequest;

use crate::config::{default_hindsight_bank, ModestyConfig, DEFAULT_HINDSIGHT_BANK};

// ---------------------------------------------------------------------------
// Pillar 5: Compartmented Scopes (~/.modesty/scopes.toml)
// ---------------------------------------------------------------------------

fn default_max_repair_rounds() -> u8 {
    1
}

/// Controls how aggressively the turn loop enforces post-mutation double-checking.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum VerificationMode {
    #[default]
    Off,
    Advisory,
    EnforceAfterMutation,
}

/// Scope-specific verification profile for in-turn self-checking.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct VerificationProfile {
    #[serde(default)]
    pub mode: VerificationMode,
    #[serde(default)]
    pub required_verify_tools: Vec<String>,
    #[serde(default)]
    pub check_deliverable_attach: bool,
    #[serde(default)]
    pub run_critic_on_deep_loop: bool,
    /// Bounded automatic repair attempts if verification fails after a mutation (clamped 0..=1).
    #[serde(default = "default_max_repair_rounds")]
    pub max_repair_rounds: u8,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ScopeDefinition {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub allowed_roots: Vec<String>,
    #[serde(default)]
    pub denied_subpaths: Vec<String>,
    #[serde(default = "default_hindsight_bank")]
    pub hindsight_bank: String,
    #[serde(default)]
    pub no_rsi_export: bool,
    /// When `true`, refuses cloud LLM providers (`openrouter/*`, `gemini/*`, `nous/*`)
    /// and non-local/non-private `base_url` endpoints before any turn leaves the host.
    #[serde(default)]
    pub local_only: bool,
    /// When `false`, denies `web_search`, `web_fetch`, and outbound `send_message` effects
    /// and hides web tools from the turn catalog to prevent indirect prompt-injection leaks.
    #[serde(default = "default_true")]
    pub allow_web_egress: bool,
    /// When `true`, an empty `enabled_plugins` list denies all MCP plugins instead of
    /// permitting all installed plugins.
    #[serde(default)]
    pub restrict_plugins: bool,
    #[serde(default)]
    pub locked_reason: Option<String>,
    #[serde(default)]
    pub accent_hint: String,
    /// Optional allow-list of MCP plugin names active in this scope (empty = all plugins pass
    /// unless `restrict_plugins = true`).
    #[serde(default)]
    pub enabled_plugins: Vec<String>,
    /// Optional scope-specific verification profile (defaults by scope kind when omitted).
    #[serde(default)]
    pub verification: Option<VerificationProfile>,
}

impl ScopeDefinition {
    /// Only the folders this scope blocks: none of its allowed roots, plugins or memory bank.
    /// `None` if it blocks nothing.
    pub(crate) fn blocked_folders_only(self) -> Option<Self> {
        if self.denied_subpaths.iter().all(|p| p.trim().is_empty()) {
            return None;
        }
        Some(Self {
            allowed_roots: Vec::new(),
            enabled_plugins: Vec::new(),
            hindsight_bank: String::new(),
            no_rsi_export: false,
            locked_reason: None,
            ..self
        })
    }

    pub fn effective_verification_profile(&self) -> VerificationProfile {
        if let Some(ref v) = self.verification {
            return v.clone();
        }
        match self.name.trim().to_ascii_lowercase().as_str() {
            "code" => VerificationProfile {
                mode: VerificationMode::EnforceAfterMutation,
                required_verify_tools: vec![
                    "sandbox_test".to_string(),
                    "cargo test".to_string(),
                    "cargo check".to_string(),
                    "pytest".to_string(),
                    "npm test".to_string(),
                    "node --check".to_string(),
                ],
                check_deliverable_attach: true,
                run_critic_on_deep_loop: true,
                max_repair_rounds: 1,
            },
            "accounting" => VerificationProfile {
                mode: VerificationMode::EnforceAfterMutation,
                required_verify_tools: vec!["python_calc".to_string(), "sandbox_test".to_string()],
                check_deliverable_attach: true,
                run_critic_on_deep_loop: true,
                max_repair_rounds: 1,
            },
            "fleet" => VerificationProfile {
                mode: VerificationMode::Advisory,
                required_verify_tools: vec!["sys_probe".to_string()],
                check_deliverable_attach: false,
                run_critic_on_deep_loop: false,
                max_repair_rounds: 0,
            },
            "personal" => VerificationProfile {
                mode: VerificationMode::Off,
                required_verify_tools: vec![],
                check_deliverable_attach: false,
                run_critic_on_deep_loop: false,
                max_repair_rounds: 0,
            },
            _ => VerificationProfile {
                mode: VerificationMode::Advisory,
                required_verify_tools: vec![],
                check_deliverable_attach: true,
                run_critic_on_deep_loop: false,
                max_repair_rounds: 1,
            },
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ScopesFile {
    #[serde(default)]
    pub scopes: BTreeMap<String, ScopeDefinition>,
    /// Set when `scopes.toml` exists but could not be read or parsed. Scope
    /// enforcement refuses to run while this is set (fail closed).
    #[serde(skip)]
    pub load_error: Option<String>,
}

impl ScopesFile {
    pub fn builtin_defaults() -> Self {
        let mut scopes = BTreeMap::new();
        scopes.insert(
            "code".to_string(),
            ScopeDefinition {
                name: "code".to_string(),
                label: "Code".to_string(),
                description: "Local engineering workspaces; configure allowed_roots in scopes.toml to confine paths."
                    .to_string(),
                allowed_roots: vec![],
                denied_subpaths: vec![],
                hindsight_bank: "hermes-code".to_string(),
                no_rsi_export: false,
                local_only: false,
                allow_web_egress: true,
                restrict_plugins: false,
                locked_reason: None,
                accent_hint: "amber".to_string(),
                enabled_plugins: vec![],
                verification: None,
            },
        );
        scopes.insert(
            "accounting".to_string(),
            ScopeDefinition {
                name: "accounting".to_string(),
                label: "Accounting".to_string(),
                description: "Client ledger and tax compartment; local-only LLM, no web egress, explicit plugin allowlist, and zero RSI export.".to_string(),
                allowed_roots: vec![],
                denied_subpaths: vec![],
                hindsight_bank: "hermes-accounting".to_string(),
                no_rsi_export: true,
                local_only: true,
                allow_web_egress: false,
                restrict_plugins: true,
                locked_reason: Some(
                    "Accounting scope is vaulted: local-only models, web egress blocked, unlisted plugins denied, and RSI export locked to prevent client PII leakage."
                        .to_string(),
                ),
                accent_hint: "gold".to_string(),
                enabled_plugins: vec![],
                verification: None,
            },
        );
        scopes.insert(
            "fleet".to_string(),
            ScopeDefinition {
                name: "fleet".to_string(),
                label: "Fleet".to_string(),
                description: "Tailscale and systemd diagnostics only; zero home-directory file reads.".to_string(),
                allowed_roots: vec![],
                denied_subpaths: vec!["~".to_string()],
                hindsight_bank: "hermes-fleet".to_string(),
                no_rsi_export: false,
                local_only: false,
                allow_web_egress: true,
                restrict_plugins: false,
                locked_reason: Some(
                    "Fleet scope blocks home-directory file reads; only sys_probe and fleet tools are permitted."
                        .to_string(),
                ),
                accent_hint: "slate".to_string(),
                enabled_plugins: vec!["fleet".to_string()],
                verification: None,
            },
        );
        scopes.insert(
            "personal".to_string(),
            ScopeDefinition {
                name: "personal".to_string(),
                label: "Personal".to_string(),
                description: "Private personal compartment; local-only LLM, isolated Hindsight bank, and zero RSI export.".to_string(),
                allowed_roots: vec!["~/Documents".to_string(), "~/Notes".to_string()],
                denied_subpaths: vec![],
                hindsight_bank: "hermes-personal".to_string(),
                no_rsi_export: true,
                local_only: true,
                allow_web_egress: true,
                restrict_plugins: false,
                locked_reason: Some(
                    "Personal scope is private: local-only models and RSI training export is locked."
                        .to_string(),
                ),
                accent_hint: "sage".to_string(),
                enabled_plugins: vec!["kindle-pages".to_string()],
                verification: None,
            },
        );
        scopes.insert(
            "default".to_string(),
            ScopeDefinition {
                name: "default".to_string(),
                label: "Default".to_string(),
                description: "Standard workspace policy with shared Hindsight bank.".to_string(),
                allowed_roots: vec![],
                denied_subpaths: vec![],
                hindsight_bank: DEFAULT_HINDSIGHT_BANK.to_string(),
                no_rsi_export: false,
                local_only: false,
                allow_web_egress: true,
                restrict_plugins: false,
                locked_reason: None,
                accent_hint: "default".to_string(),
                enabled_plugins: vec![],
                verification: None,
            },
        );
        Self {
            scopes,
            load_error: None,
        }
    }

    pub fn load_or_default(data_dir: &Path) -> Self {
        let mut merged = Self::builtin_defaults();
        let path = data_dir.join("scopes.toml");
        let raw_text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return merged,
            Err(e) => {
                let msg = format!("{} is invalid: {e}", path.display());
                tracing::error!("{msg}; scope enforcement will refuse tool access until fixed");
                merged.load_error = Some(msg);
                return merged;
            }
        };
        let raw_val = toml::from_str::<toml::Value>(&raw_text).ok();
        let parsed = toml::from_str::<ScopesFile>(&raw_text).map_err(|e| e.to_string());
        match parsed {
            Err(e) => {
                let msg = format!("{} is invalid: {e}", path.display());
                tracing::error!("{msg}; scope enforcement will refuse tool access until fixed");
                merged.load_error = Some(msg);
            }
            Ok(parsed) => {
                let raw_scopes = raw_val
                    .as_ref()
                    .and_then(|v| v.get("scopes"))
                    .and_then(|v| v.as_table());
                for (key, mut def) in parsed.scopes {
                    let norm = key.trim().to_ascii_lowercase();
                    if norm.is_empty() {
                        continue;
                    }
                    let raw_tbl = raw_scopes
                        .and_then(|t| t.get(&key))
                        .and_then(|v| v.as_table());
                    let has_key = |k: &str| raw_tbl.is_some_and(|t| t.contains_key(k));
                    let existing = merged.scopes.get(&norm).cloned();
                    if let Some(e) = &existing {
                        // Preserve built-in safety locks when an override table omits them.
                        if !has_key("no_rsi_export") {
                            def.no_rsi_export = e.no_rsi_export;
                        }
                        if !has_key("local_only") {
                            def.local_only = e.local_only;
                        }
                        if !has_key("allow_web_egress") {
                            def.allow_web_egress = e.allow_web_egress;
                        }
                        if !has_key("restrict_plugins") {
                            def.restrict_plugins = e.restrict_plugins;
                        }
                    }
                    if def.name.trim().is_empty() {
                        def.name = norm.clone();
                    }
                    if def.label.trim().is_empty() {
                        def.label =
                            existing
                                .as_ref()
                                .map(|e| e.label.clone())
                                .unwrap_or_else(|| {
                                    let mut chars = norm.chars();
                                    match chars.next() {
                                        Some(c) => {
                                            format!("{}{}", c.to_uppercase(), chars.as_str())
                                        }
                                        None => norm.clone(),
                                    }
                                });
                    }
                    if def.description.trim().is_empty() {
                        if let Some(e) = &existing {
                            def.description = e.description.clone();
                        }
                    }
                    if def.accent_hint.trim().is_empty() {
                        def.accent_hint = existing
                            .as_ref()
                            .map(|e| e.accent_hint.clone())
                            .unwrap_or_else(|| "default".to_string());
                    }
                    if def.locked_reason.is_none() {
                        if def.no_rsi_export {
                            def.locked_reason = Some(format!(
                                "Scope '{}' has no_rsi_export enabled: turns are excluded from RSI training exports.",
                                def.label
                            ));
                        } else if let Some(e) = &existing {
                            def.locked_reason = e.locked_reason.clone();
                        }
                    }
                    if def.verification.is_none() {
                        if let Some(e) = &existing {
                            def.verification = e.verification.clone();
                        }
                    }
                    merged.scopes.insert(norm, def);
                }
            }
        }
        merged
    }

    /// Error if `scopes.toml` exists but failed to load (see `load_error`).
    pub fn ensure_valid(&self) -> Result<()> {
        match &self.load_error {
            Some(e) => anyhow::bail!("{e}; refusing scope-checked access until it is fixed"),
            None => Ok(()),
        }
    }

    pub fn get(&self, name: &str) -> Option<&ScopeDefinition> {
        let norm = name.trim().to_ascii_lowercase();
        self.scopes.get(&norm)
    }

    pub fn list(&self) -> Vec<ScopeDefinition> {
        // Stable studio display order: code, accounting, fleet, personal, default, then custom.
        let preferred = ["code", "accounting", "fleet", "personal", "default"];
        let mut out = Vec::with_capacity(self.scopes.len());
        for key in preferred {
            if let Some(def) = self.scopes.get(key) {
                out.push(def.clone());
            }
        }
        for (k, def) in &self.scopes {
            if !preferred.contains(&k.as_str()) {
                out.push(def.clone());
            }
        }
        out
    }
}

/// Hard invariant helper: returns `false` whenever an active scope marks `no_rsi_export = true`.
pub fn should_record_rsi_for_scope(scope: Option<&ScopeDefinition>) -> bool {
    !scope.is_some_and(|s| s.no_rsi_export)
}

/// Returns `true` when `base_url` targets a loopback, RFC1918 private, Tailscale/CGNAT,
/// IPv6 ULA, `.local`, or `.ts.net` host (never a public internet cloud API).
fn is_local_or_private_llm_url(base_url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(base_url.trim()) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let clean = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if clean == "localhost"
        || clean.ends_with(".localhost")
        || clean.ends_with(".local")
        || clean.ends_with(".ts.net")
        || clean.ends_with(".internal")
    {
        return true;
    }
    if let Ok(ip) = clean.parse::<std::net::IpAddr>() {
        return modesty_effects::is_blocked_ip(ip);
    }
    false
}

/// Enforce `scope.local_only`: refuse cloud router models (`openrouter/*`, `gemini/*`,
/// `nous/*`, or `profile.is_cloud`) and public-internet `base_url` endpoints before any
/// turn leaves the host.
pub fn enforce_scope_model_locality(
    scope: Option<&ScopeDefinition>,
    model: &str,
    base_url: &str,
    profile: &crate::tool_adapt::ModelProfile,
) -> Result<()> {
    let Some(sc) = scope else {
        return Ok(());
    };
    if !sc.local_only {
        return Ok(());
    }
    let lower = model.trim().to_ascii_lowercase();
    let is_cloud_prefix = lower.starts_with("openrouter/")
        || lower.starts_with("gemini/")
        || lower.starts_with("nous/");
    if profile.is_cloud || is_cloud_prefix {
        anyhow::bail!(
            "scope '{}' is locked to local-only models (local_only = true); refusing cloud model '{}'. Switch to a local model or another scope.",
            sc.name,
            model.trim()
        );
    }
    if !is_local_or_private_llm_url(base_url) {
        anyhow::bail!(
            "scope '{}' is locked to local-only models (local_only = true); refusing non-local endpoint '{}'.",
            sc.name,
            base_url.trim()
        );
    }
    Ok(())
}

fn resolve_path_for_scope_depth(path: &Path, depth: u8) -> PathBuf {
    use std::ffi::OsString;
    if depth >= 16 {
        return modesty_effects::normalize_lexical(path);
    }
    let raw_str = path.to_string_lossy();
    let expanded = if raw_str.starts_with('~') {
        ModestyConfig::expand_path(&raw_str)
    } else {
        path.to_path_buf()
    };
    let abs = if expanded.is_absolute() {
        expanded
    } else if let Ok(cwd) = std::env::current_dir() {
        cwd.join(expanded)
    } else {
        expanded
    };

    if let Ok(canon) = std::fs::canonicalize(&abs) {
        return canon;
    }

    // Walk up ancestors until we find an existing path (handling dangling symlinks too).
    let mut cur = abs.as_path();
    let mut tail: Vec<OsString> = Vec::new();
    loop {
        if let Ok(meta) = std::fs::symlink_metadata(cur) {
            if meta.file_type().is_symlink() {
                if let Ok(canon) = std::fs::canonicalize(cur) {
                    let mut combined = canon;
                    for seg in tail.into_iter().rev() {
                        combined.push(seg);
                    }
                    return modesty_effects::normalize_lexical(&combined);
                }
                if let Ok(link_target) = std::fs::read_link(cur) {
                    let resolved_link = if link_target.is_absolute() {
                        link_target
                    } else {
                        cur.parent()
                            .unwrap_or_else(|| Path::new("/"))
                            .join(link_target)
                    };
                    let mut combined = resolved_link;
                    for seg in tail.into_iter().rev() {
                        combined.push(seg);
                    }
                    return resolve_path_for_scope_depth(&combined, depth + 1);
                }
            }
            if let Ok(canon) = std::fs::canonicalize(cur) {
                let mut combined = canon;
                for seg in tail.into_iter().rev() {
                    combined.push(seg);
                }
                return modesty_effects::normalize_lexical(&combined);
            }
        }
        match (cur.file_name(), cur.parent()) {
            (Some(name), Some(parent)) => {
                tail.push(name.to_os_string());
                cur = parent;
            }
            _ => break,
        }
    }
    modesty_effects::normalize_lexical(&abs)
}

/// Safely resolve a target path for scope enforcement, following symlinks (including dangling
/// symlinks) and walking parent ancestors when the target does not exist yet.
pub fn resolve_path_for_scope(path: &Path) -> PathBuf {
    resolve_path_for_scope_depth(path, 0)
}

pub(crate) fn path_contains_component_subsequence(path: &Path, sub: &Path) -> bool {
    modesty_effects::path_contains_component_subsequence(path, sub)
}

pub(crate) fn resolve_tool_path(cwd: &str, raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return PathBuf::from(cwd);
    }
    if trimmed.starts_with('~') {
        ModestyConfig::expand_path(trimmed)
    } else if Path::new(trimmed).is_absolute() {
        PathBuf::from(trimmed)
    } else {
        PathBuf::from(cwd).join(trimmed)
    }
}

/// Extract target file paths referenced in unified diff `---` / `+++` headers.
pub fn extract_diff_target_paths(diff: &str) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = Vec::new();
    for line in diff.lines() {
        let raw = if let Some(rest) = line.strip_prefix("+++ ") {
            rest
        } else if let Some(rest) = line.strip_prefix("--- ") {
            rest
        } else {
            continue;
        };
        let tok = raw.split('\t').next().unwrap_or(raw).trim();
        if tok.is_empty() || tok == "/dev/null" {
            continue;
        }
        let cleaned = tok
            .strip_prefix("a/")
            .or_else(|| tok.strip_prefix("b/"))
            .unwrap_or(tok);
        if cleaned.is_empty() {
            continue;
        }
        let pb = PathBuf::from(cleaned);
        if !paths.contains(&pb) {
            paths.push(pb);
        }
    }
    paths
}

/// Enforce a `ScopeDefinition`'s `denied_subpaths` and `allowed_roots` against `path`.
pub fn enforce_scope_path_for_def(scope: Option<&ScopeDefinition>, path: &Path) -> Result<()> {
    let Some(sc) = scope else {
        return Ok(());
    };
    let resolved = resolve_path_for_scope(path);

    for denied_raw in &sc.denied_subpaths {
        let trimmed = denied_raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let expanded = ModestyConfig::expand_path(trimmed);
        if expanded.is_absolute() {
            let denied_resolved = resolve_path_for_scope(&expanded);
            if resolved.starts_with(&denied_resolved) {
                anyhow::bail!(
                    "scope '{}' denies access to '{}' (matches denied subpath '{}')",
                    sc.name,
                    path.display(),
                    trimmed
                );
            }
        } else {
            let sub = Path::new(trimmed);
            if path_contains_component_subsequence(&resolved, sub) || resolved.ends_with(sub) {
                anyhow::bail!(
                    "scope '{}' denies access to '{}' (matches denied subpath '{}')",
                    sc.name,
                    path.display(),
                    trimmed
                );
            }
            if let Some(home) = dirs::home_dir() {
                let home_denied = resolve_path_for_scope(&home.join(sub));
                if resolved.starts_with(&home_denied) {
                    anyhow::bail!(
                        "scope '{}' denies access to '{}' (matches denied subpath '{}')",
                        sc.name,
                        path.display(),
                        trimmed
                    );
                }
            }
        }
    }

    if !sc.allowed_roots.is_empty() {
        let mut inside_any = false;
        for root_raw in &sc.allowed_roots {
            let trimmed = root_raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let root_resolved = resolve_path_for_scope(&ModestyConfig::expand_path(trimmed));
            if resolved.starts_with(&root_resolved) {
                inside_any = true;
                break;
            }
        }
        if !inside_any {
            anyhow::bail!(
                "scope '{}' denies access to '{}': outside allowed roots [{}]",
                sc.name,
                path.display(),
                sc.allowed_roots.join(", ")
            );
        }
    }
    Ok(())
}

/// Like `enforce_scope_path_for_def`, but permits read-only inspection of offloaded
/// tool outputs inside `<data_dir>/scratch` when an `allowed_roots` scope is active
/// (while still enforcing any explicit `denied_subpaths`).
pub(crate) fn enforce_scope_read_path_for_def(
    scope: Option<&ScopeDefinition>,
    data_dir: &Path,
    path: &Path,
) -> Result<()> {
    match enforce_scope_path_for_def(scope, path) {
        Ok(()) => Ok(()),
        Err(orig_err) => {
            let Some(sc) = scope else {
                return Ok(());
            };
            let resolved = resolve_path_for_scope(path);
            let scratch_root = resolve_path_for_scope(&data_dir.join("scratch"));
            if !resolved.starts_with(&scratch_root) {
                return Err(orig_err);
            }
            // Still enforce explicit denied_subpaths even inside scratch
            let mut read_only_sc = sc.clone();
            read_only_sc.allowed_roots.clear();
            enforce_scope_path_for_def(Some(&read_only_sc), path)
        }
    }
}

/// Enforce a `ScopeDefinition`'s `enabled_plugins` allow-list against `plugin_name`.
pub fn enforce_scope_plugin_for_def(
    scope: Option<&ScopeDefinition>,
    plugin_name: &str,
) -> Result<()> {
    let Some(sc) = scope else {
        return Ok(());
    };
    if sc.enabled_plugins.is_empty() {
        if sc.restrict_plugins {
            anyhow::bail!(
                "scope '{}' denies MCP plugin '{}' (restrict_plugins is enabled with an empty allowlist)",
                sc.name,
                plugin_name.trim()
            );
        }
        return Ok(());
    }
    if sc
        .enabled_plugins
        .iter()
        .any(|p| p.trim() == "*" || p.trim().eq_ignore_ascii_case("all"))
    {
        return Ok(());
    }
    let clean = plugin_name.trim();
    if sc
        .enabled_plugins
        .iter()
        .any(|allowed| allowed.trim().eq_ignore_ascii_case(clean))
    {
        return Ok(());
    }
    anyhow::bail!(
        "scope '{}' denies MCP plugin '{}' (enabled_plugins: [{}])",
        sc.name,
        clean,
        sc.enabled_plugins.join(", ")
    )
}

/// Enforce scope path/plugin/egress constraints for an `EffectRequest`.
pub(crate) fn enforce_scope_for_effect(
    scope: Option<&ScopeDefinition>,
    default_cwd: &str,
    req: &EffectRequest,
) -> Result<()> {
    let Some(sc) = scope else {
        return Ok(());
    };
    match req {
        EffectRequest::WriteFile { path, .. }
        | EffectRequest::EditFile { path, .. }
        | EffectRequest::FileAttach { path, .. } => {
            let full = resolve_tool_path(default_cwd, path);
            enforce_scope_path_for_def(Some(sc), &full)?;
        }
        EffectRequest::ApplyVerifiedDiff { repo_dir, diff, .. } => {
            let repo_path = resolve_tool_path(default_cwd, repo_dir);
            enforce_scope_path_for_def(Some(sc), &repo_path)?;
            for rel in extract_diff_target_paths(diff) {
                let target = if rel.is_absolute() {
                    rel
                } else {
                    repo_path.join(rel)
                };
                enforce_scope_path_for_def(Some(sc), &target)?;
            }
        }
        EffectRequest::ExecCommand { cwd, .. } => {
            let dir = cwd
                .as_deref()
                .map(|c| resolve_tool_path(default_cwd, c))
                .unwrap_or_else(|| resolve_tool_path(default_cwd, ""));
            enforce_scope_path_for_def(Some(sc), &dir)?;
        }
        EffectRequest::PluginTool { plugin, .. } => {
            enforce_scope_plugin_for_def(Some(sc), plugin)?;
        }
        EffectRequest::WebSearch { .. }
        | EffectRequest::WebSearchEx { .. }
        | EffectRequest::WebFetch { .. }
        | EffectRequest::SendMessage { .. }
            if !sc.allow_web_egress =>
        {
            anyhow::bail!(
                "scope '{}' denies external egress '{}' (allow_web_egress = false)",
                sc.name,
                req.kind_name()
            );
        }
        _ => {}
    }
    Ok(())
}

/// Split a POSIX command string into top-level command segments respecting single/double
/// quotes and backslash escapes. Segments following `||` are flagged as conditional fallback
/// branches so `true || cargo test` can never forge a verification badge.
fn split_shell_segments_quote_aware(command: &str) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut after_or = false;
    let chars: Vec<char> = command.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if escaped {
            cur.push(c);
            escaped = false;
            i += 1;
            continue;
        }
        if !in_single && c == '\\' {
            escaped = true;
            cur.push(c);
            i += 1;
            continue;
        }
        if !in_double && c == '\'' {
            in_single = !in_single;
            cur.push(c);
            i += 1;
            continue;
        }
        if !in_single && c == '"' {
            in_double = !in_double;
            cur.push(c);
            i += 1;
            continue;
        }
        if !in_single && !in_double {
            if c == '&' && i + 1 < chars.len() && chars[i + 1] == '&' {
                out.push((std::mem::take(&mut cur), after_or));
                after_or = false;
                i += 2;
                continue;
            }
            if c == '|' && i + 1 < chars.len() && chars[i + 1] == '|' {
                out.push((std::mem::take(&mut cur), after_or));
                after_or = true;
                i += 2;
                continue;
            }
            if c == ';' || c == '\n' {
                out.push((std::mem::take(&mut cur), after_or));
                after_or = false;
                i += 1;
                continue;
            }
            if c == '|' {
                out.push((std::mem::take(&mut cur), after_or));
                i += 1;
                continue;
            }
        }
        cur.push(c);
        i += 1;
    }
    if !cur.trim().is_empty() {
        out.push((cur, after_or));
    }
    out
}

/// Returns `true` if `command` executes a genuine test, build, check, or lint verifier.
/// Quote-aware: ignores benign output commands like `echo "x; cargo test"`, short-circuited
/// `||` fallbacks like `true || cargo test`, and `--help`/`--version` probes.
pub fn is_verification_command(command: &str) -> bool {
    for (seg, is_or_fallback) in split_shell_segments_quote_aware(command) {
        if is_or_fallback {
            continue;
        }
        let mut tokens = seg.split_whitespace().peekable();
        // Skip env assignments (FOO=bar), `env`, `timeout <n>`, `nice`, etc.
        while let Some(&tok) = tokens.peek() {
            if tok == "env" || tok == "nice" || tok == "nohup" {
                tokens.next();
                continue;
            }
            if tok == "timeout" {
                tokens.next();
                let _ = tokens.next(); // duration arg
                continue;
            }
            if tok.contains('=') && !tok.starts_with('-') && !tok.starts_with('/') {
                tokens.next();
                continue;
            }
            break;
        }
        let Some(bin_raw) = tokens.next() else {
            continue;
        };
        let bin = Path::new(bin_raw)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(bin_raw);
        let rest: Vec<&str> = tokens.collect();
        if rest
            .iter()
            .any(|a| matches!(*a, "--help" | "-h" | "--version" | "-V"))
        {
            continue;
        }
        let sub = rest.first().copied().unwrap_or("");
        let sub2 = rest.get(1).copied().unwrap_or("");

        let matched = match bin {
            "cargo" => matches!(sub, "test" | "check" | "clippy" | "build" | "nextest"),
            "pytest" | "py.test" | "vitest" | "jest" | "ctest" | "rspec" | "phpunit" | "mypy"
            | "eslint" | "flake8" | "tsc" => true,
            "ruff" => matches!(sub, "check" | "format"),
            "python" | "python3" => {
                (sub == "-m" && matches!(sub2, "unittest" | "pytest" | "py_compile" | "mypy"))
                    || rest.iter().any(|a| *a == "--self-test" || *a == "--test")
            }
            "node" => rest.iter().any(|a| *a == "--check" || *a == "--test"),
            "npm" | "pnpm" | "yarn" | "bun" => {
                matches!(sub, "test" | "check" | "build")
                    || (sub == "run"
                        && matches!(sub2, "test" | "check" | "build" | "lint" | "typecheck"))
            }
            "go" => matches!(sub, "test" | "vet" | "build"),
            "make" => matches!(sub, "test" | "check" | "lint" | "verify"),
            "mvn" | "gradle" | "gradlew" => matches!(sub, "test" | "check" | "verify" | "build"),
            "rustc" => rest.contains(&"--test"),
            _ => false,
        };
        if matched {
            return true;
        }
    }
    false
}
