use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::Result;

use crate::checkpoints::MAX_COMPLETED_RECORDS;
use crate::config::HarnessMode;
use crate::events::GoalLogEntry;
use crate::memory::{load_repo_rules, MemorySnapshot, SkillRegistry};
use crate::orders::{
    firm_orders_md_path, orders_md_path, read_orders_md_capped, standing_orders_toml_path,
    validate_standing_orders_candidate, write_text_atomic, OrdersFile, OrdersSnapshot,
    DEFAULT_ORDERS_MD, DEFAULT_STANDING_ORDERS_TOML, MAX_ORDERS_MD_BYTES,
};
use crate::personas::persona_by_name;
use crate::scopes::ScopeDefinition;
use crate::tool_adapt::{self, ModelProfile};
use crate::updates::sha256_bytes;
use crate::RsiPromptSpec;

use super::{FrozenSessionPrompt, ModestyRuntime, SavedPromptPins};

pub(crate) const PINNED_GUARDRAILS_FILE: &str = "pinned_guardrails.json";
const PINNED_GUARDRAILS_HEADER: &str = "## Pinned RSI Guardrails (auto-verified)";
const PINNED_GUARDRAILS_MAX_BYTES: usize = 1200;
const PINNED_GUARDRAILS_MAX_TOKENS: usize = 300;

#[derive(serde::Deserialize)]
struct PinnedGuardrailsDoc {
    #[serde(default)]
    rules: Vec<PinnedGuardrailRule>,
}

#[derive(serde::Deserialize)]
struct PinnedGuardrailRule {
    #[serde(default)]
    id: String,
    #[serde(default)]
    text: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    promoted_at: String,
    #[serde(default)]
    last_eval_delta: f64,
}

fn estimate_pinned_tokens(text: &str) -> usize {
    let words = text.split_whitespace().count();
    let by_words = ((words as f64) * 1.35).ceil() as usize;
    let by_chars = text.chars().count().div_ceil(4);
    by_words.max(by_chars)
}

impl ModestyRuntime {
    pub(crate) fn read_memory_file(&self, filename: &str) -> String {
        let path = self.data_dir_path().join(filename);
        std::fs::read_to_string(path).unwrap_or_default()
    }

    /// The gateway owner's first name, parsed from USER.md (a "- Name:"
    /// line, or the "# User Profile (Name)" title). Goal/plan prompt
    /// sections address the owner by this name; a gateway provisioned for
    /// someone else must never call them by the first owner's name.
    /// Returns None when USER.md names nobody.
    pub(crate) fn owner_first_name(&self) -> Option<String> {
        parse_owner_first_name(&self.read_memory_file("USER.md"))
    }

    pub fn write_memory_file(&self, filename: &str, content: &str) -> Result<PathBuf> {
        let allowed = matches!(filename, "SOUL.md" | "MEMORY.md" | "USER.md");
        if !allowed {
            anyhow::bail!(
                "unsupported memory file: {filename} (allowed: SOUL.md, MEMORY.md, USER.md)"
            );
        }
        if content.len() > MEMORY_FILE_LIMIT {
            anyhow::bail!("memory file exceeds 32KB limit");
        }
        let dir = self.data_dir_path();
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(filename);
        // Reading a memory file never fails: one that cannot be read looks empty. Saving over
        // it would then lose what is in it, so only replace a file that can be read.
        if let Err(e) = std::fs::read_to_string(&path) {
            if e.kind() != std::io::ErrorKind::NotFound {
                anyhow::bail!("{filename} could not be read ({e}), so it was left unchanged");
            }
        }
        std::fs::write(&path, content)?;
        Ok(path)
    }

    /// Adds lines that the user brought over from another assistant to `MEMORY.md`, all of them or
    /// none. What is there already is not added again, and the old file is kept in `backups`.
    pub fn import_memories(&self, from: &str, items: &[String]) -> Result<ImportedMemories> {
        let flat = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
        let key = |s: &str| s.trim_start_matches(['-', '*', ' ']).to_lowercase();
        let old = self.read_memory_file("MEMORY.md");
        let mut have: std::collections::HashSet<String> =
            old.lines().map(|l| key(&flat(l))).collect();
        let (mut lines, mut known) = (Vec::new(), 0);
        for item in items {
            let line = self.scrub(&flat(item));
            let line = crate::truncate_with_ellipsis(line.trim_start_matches(['-', '*', ' ']), 600);
            // A heading or a prompt section would change how the notes around it are read.
            let line = line.trim_start_matches('#').trim();
            if line.is_empty() {
                continue;
            }
            if have.insert(key(line)) {
                lines.push(format!("- {line}"));
            } else {
                known += 1;
            }
        }
        let mut done = ImportedMemories {
            added: lines.len(),
            known,
            always_read: old.len() <= MEMORY_ALWAYS_READ,
        };
        if lines.is_empty() {
            return Ok(done);
        }
        let from = crate::truncate_with_ellipsis(flat(from).trim_start_matches('#').trim(), 40);
        let from = if from.is_empty() {
            "another assistant"
        } else {
            &from
        };
        let day = chrono::Local::now().format("%Y-%m-%d");
        let before = match old.trim_end() {
            "" => String::new(),
            text => format!("{text}\n\n"),
        };
        let new = format!(
            "{before}## From {from}, brought over on {day}\n{}\n",
            lines.join("\n")
        );
        if new.len() > MEMORY_FILE_LIMIT {
            anyhow::bail!(
                "That is too much at once: there is room for about {} more letters. Choose fewer lines.",
                MEMORY_FILE_LIMIT.saturating_sub(old.len() + 60)
            );
        }
        if !old.is_empty() {
            let keep = self.data_dir_path().join("backups");
            std::fs::create_dir_all(&keep)?;
            let now = chrono::Local::now().format("%Y%m%d-%H%M%S%.3f");
            modesty_secrets::write_atomic_private(
                &keep.join(format!("MEMORY.md.{now}")),
                old.as_bytes(),
            )?;
        }
        self.write_memory_file("MEMORY.md", &new)?;
        done.always_read = new.len() <= MEMORY_ALWAYS_READ;
        Ok(done)
    }

    pub async fn memory_snapshot(&self) -> MemorySnapshot {
        MemorySnapshot {
            soul: self.read_memory_file("SOUL.md"),
            memory: self.read_memory_file("MEMORY.md"),
            user: self.read_memory_file("USER.md"),
            data_dir: self.data_dir_path().to_string_lossy().to_string(),
            hindsight: self.hindsight.status().await,
        }
    }

    pub fn load_orders_file(&self) -> OrdersFile {
        OrdersFile::load_or_default(&self.data_dir_path(), Some(&self.config.policy))
    }

    pub fn orders_snapshot(&self) -> OrdersSnapshot {
        let dir = self.data_dir_path();
        let loaded = self.load_orders_file();
        let standing_toml =
            std::fs::read_to_string(standing_orders_toml_path(&dir)).unwrap_or_default();
        OrdersSnapshot {
            firm_orders_md: read_orders_md_capped(&firm_orders_md_path(&dir)),
            orders_md: read_orders_md_capped(&orders_md_path(&dir)),
            standing_orders_toml: standing_toml,
            defaults: loaded.defaults,
            orders: loaded.orders,
            firm_orders_active: loaded.firm_orders_active,
            load_error: loaded.load_error,
            data_dir: dir.to_string_lossy().to_string(),
        }
    }

    /// Human-authenticated update for `~/.modesty/ORDERS.md`.
    /// Never exposed as an autonomous LLM tool; every edit is logged to `audit.db`.
    pub fn write_orders_md_human_only(&self, content: &str) -> Result<PathBuf> {
        if content.len() > MAX_ORDERS_MD_BYTES {
            anyhow::bail!("ORDERS.md exceeds {} byte limit", MAX_ORDERS_MD_BYTES);
        }
        let path = orders_md_path(&self.data_dir_path());
        write_text_atomic(&path, content)?;
        self.effects.record_custom_audit(
            "orders-human",
            "orders_md_update",
            &format!("Updated {} ({} bytes)", path.display(), content.len()),
            "human_approved",
            true,
            "human-authenticated ORDERS.md update",
        );
        Ok(path)
    }

    /// Human-authenticated update for `~/.modesty/standing-orders.toml`.
    /// Validates syntax, tier ceilings, allow-lists, and firm locks BEFORE writing atomically.
    pub fn write_standing_orders_human_only(&self, toml_text: &str) -> Result<OrdersFile> {
        let dir = self.data_dir_path();
        let merged =
            validate_standing_orders_candidate(&dir, toml_text, Some(&self.config.policy))?;
        let path = standing_orders_toml_path(&dir);
        write_text_atomic(&path, toml_text)?;
        self.effects.record_custom_audit(
            "orders-human",
            "standing_orders_update",
            &format!(
                "Updated {} ({} orders, allow_tier2={})",
                path.display(),
                merged.orders.len(),
                merged.defaults.allow_tier2
            ),
            "human_approved",
            true,
            "human-authenticated standing-orders.toml update",
        );
        Ok(merged)
    }

    /// Initialize starter `ORDERS.md` and `standing-orders.toml` if not yet present.
    pub fn init_default_orders_human_only(&self) -> Result<(bool, bool)> {
        let dir = self.data_dir_path();
        std::fs::create_dir_all(&dir)?;
        let mut created_md = false;
        let mut created_toml = false;
        let md_path = orders_md_path(&dir);
        if !md_path.exists() {
            write_text_atomic(&md_path, DEFAULT_ORDERS_MD)?;
            created_md = true;
        }
        let toml_path = standing_orders_toml_path(&dir);
        if !toml_path.exists() {
            write_text_atomic(&toml_path, DEFAULT_STANDING_ORDERS_TOML)?;
            created_toml = true;
        }
        if created_md || created_toml {
            self.effects.record_custom_audit(
                "orders-human",
                "orders_init",
                &format!(
                    "Initialized default General Orders (ORDERS.md={}, standing-orders.toml={})",
                    created_md, created_toml
                ),
                "human_approved",
                true,
                "human-authenticated orders init",
            );
        }
        Ok((created_md, created_toml))
    }

    /// Build a compact (<= 6 line) General Orders reinforcement digest injected only after
    /// intra-turn / overflow compaction so long sessions resist governance decay without
    /// churning the message-0 KV prefix.
    pub fn compact_orders_digest(&self) -> Option<String> {
        let dir = self.data_dir_path();
        let firm_md = read_orders_md_capped(&firm_orders_md_path(&dir));
        let owner_md = read_orders_md_capped(&orders_md_path(&dir));
        let mut items: Vec<String> = Vec::new();
        for src in [&firm_md, &owner_md] {
            for line in src.lines() {
                let t = line.trim();
                let is_order_line = t
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_digit() || c == '-' || c == '*');
                if is_order_line && t.len() >= 6 {
                    items.push(t.chars().take(140).collect());
                    if items.len() >= 5 {
                        break;
                    }
                }
            }
            if items.len() >= 5 {
                break;
            }
        }
        if items.is_empty() {
            return None;
        }
        Some(format!(
            "[Post-Compaction Authority & General Orders Reminder]\n\
             Precedence: Hard Safety Invariants > Current Direct Turn/Plan > General Orders > Standing Goal.\n{}",
            items.join("\n")
        ))
    }

    /// Build the full system prompt hot-loaded with SOUL.md, USER.md, and MEMORY.md.
    /// Kept deterministic across turns of a session to preserve Basalt's KV prefix cache.
    pub async fn compose_system_prompt(&self) -> String {
        self.compose_system_prompt_for_scope(None).await
    }

    pub async fn compose_system_prompt_for_scope(&self, scope: Option<&ScopeDefinition>) -> String {
        let active_model = self.active_model().await;
        let profile = self.basalt.model_profile(&active_model);
        self.compose_system_prompt_for_scope_and_profile(scope, &profile)
            .await
    }

    pub async fn compose_system_prompt_for_scope_and_profile(
        &self,
        scope: Option<&ScopeDefinition>,
        profile: &ModelProfile,
    ) -> String {
        self.compose_system_prompt_for_scope_and_profile_with_base(scope, profile, None)
            .await
    }

    pub(crate) fn load_pinned_guardrails_block(&self) -> Option<String> {
        let path = self.data_dir_path().join(PINNED_GUARDRAILS_FILE);
        let raw = std::fs::read_to_string(path).ok()?;
        let doc: PinnedGuardrailsDoc = serde_json::from_str(&raw).ok()?;
        let mut active: Vec<PinnedGuardrailRule> = doc
            .rules
            .into_iter()
            .filter(|r| r.status.trim().eq_ignore_ascii_case("active") && !r.text.trim().is_empty())
            .collect();
        if active.is_empty() {
            return None;
        }
        active.sort_by(|a, b| {
            let da = if a.last_eval_delta.is_finite() {
                a.last_eval_delta
            } else {
                0.0
            };
            let db = if b.last_eval_delta.is_finite() {
                b.last_eval_delta
            } else {
                0.0
            };
            db.total_cmp(&da)
                .then_with(|| b.promoted_at.cmp(&a.promoted_at))
                .then_with(|| a.id.cmp(&b.id))
        });

        let mut block = String::from(PINNED_GUARDRAILS_HEADER);
        let mut included = 0usize;
        for rule in active {
            let line = rule.text.trim();
            let candidate = format!("{block}\n{line}");
            if candidate.len() <= PINNED_GUARDRAILS_MAX_BYTES
                && estimate_pinned_tokens(&candidate) <= PINNED_GUARDRAILS_MAX_TOKENS
            {
                block = candidate;
                included += 1;
            }
        }
        (included > 0).then_some(block)
    }

    pub async fn compose_system_prompt_for_scope_and_profile_with_base(
        &self,
        scope: Option<&ScopeDefinition>,
        profile: &ModelProfile,
        base_override: Option<&str>,
    ) -> String {
        self.compose_system_prompt_with_options(scope, profile, base_override, None, true)
            .await
    }

    pub async fn compose_system_prompt_with_options(
        &self,
        scope: Option<&ScopeDefinition>,
        profile: &ModelProfile,
        base_override: Option<&str>,
        harness_override: Option<HarnessMode>,
        include_pinned_guardrails: bool,
    ) -> String {
        let memory = self.read_memory_file("MEMORY.md");
        self.compose_system_prompt_with_memory(
            scope,
            profile,
            base_override,
            harness_override,
            include_pinned_guardrails,
            HeadContext {
                memory: &memory,
                own_app_chat: false,
            },
        )
        .await
    }

    /// Build the system prompt around the given `MEMORY.md` text instead of the current file,
    /// so a head that was frozen before later appends can be built again.
    async fn compose_system_prompt_with_memory(
        &self,
        scope: Option<&ScopeDefinition>,
        profile: &ModelProfile,
        base_override: Option<&str>,
        harness_override: Option<HarnessMode>,
        include_pinned_guardrails: bool,
        HeadContext {
            memory,
            own_app_chat,
        }: HeadContext<'_>,
    ) -> String {
        let raw_base = match base_override.map(str::trim).filter(|s| !s.is_empty()) {
            Some(ov) => ov.to_string(),
            None => self.live_system_prompt.read().await.clone(),
        };
        let effective_mode = match harness_override {
            Some(mode) => mode,
            None => self.active_harness_mode().await,
        };
        let minimal_mode = effective_mode.is_minimal_for(profile);
        let lean_cold_start = effective_mode.uses_lean_cold_start(profile);
        // Derive message-0 callable tool names strictly from the static/session-stable
        // surface (flags = false, false, false) so mutable `/plan` and `/goal` state never
        // mutates message 0 or invalidates FrozenSessionPrompt KV pins.
        let base_tools = self
            .turn_tool_specs_for_session_with_gating(scope, false, false, false, lean_cold_start)
            .await;
        let round_tools = self
            .select_turn_tool_catalog_with_mode(base_tools, profile, Some(effective_mode))
            .await;
        let callable_tool_names: Vec<String> = round_tools
            .iter()
            .filter_map(|s| {
                s.pointer("/function/name")
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
            })
            .collect();
        let callable_refs: Vec<&str> = callable_tool_names.iter().map(String::as_str).collect();
        let has_callable = |name: &str| callable_refs.contains(&name);

        let base = if base_override.map(str::trim).unwrap_or("").is_empty() {
            if minimal_mode {
                tool_adapt::minimal_frontier_system_lead_for_tools(profile, &callable_refs)
            } else if lean_cold_start {
                lean_local_system_lead_for_tools(profile, &callable_refs)
            } else {
                tool_adapt::adapt_system_prompt_for_profile_and_tools(
                    &raw_base,
                    profile,
                    &callable_refs,
                )
            }
        } else {
            tool_adapt::adapt_system_prompt_for_profile_and_tools(
                &raw_base,
                profile,
                &callable_refs,
            )
        };
        let mut sections = vec![base.clone()];
        if !profile.is_cloud && include_pinned_guardrails {
            if let Some(pinned) = self.load_pinned_guardrails_block() {
                sections.push(pinned);
            }
        }
        let soul = self.read_memory_file("SOUL.md");
        let soul_trimmed = soul.trim();
        if !soul_trimmed.is_empty() {
            let soul_raw = if minimal_mode || lean_cold_start {
                strip_local_routing_guardrails(soul_trimmed)
            } else {
                soul_trimmed.to_string()
            };
            if !soul_raw.is_empty() {
                let soul_body = if lean_cold_start {
                    cap_prompt_section(
                        &soul_raw,
                        800,
                        "[... truncated; full text at ~/.modesty/SOUL.md ...]",
                    )
                } else {
                    cap_prompt_section(
                        &soul_raw,
                        2_048,
                        "[... truncated; full text at ~/.modesty/SOUL.md ...]",
                    )
                };
                sections.push(format!(
                    "## Soul & Voice (`~/.modesty/SOUL.md`)\n{soul_body}"
                ));
            }
        }
        let user = self.read_memory_file("USER.md");
        let user_trimmed = user.trim();
        if !user_trimmed.is_empty() {
            let user_body = if lean_cold_start {
                cap_prompt_section(
                    user_trimmed,
                    512,
                    "[... truncated; full text at ~/.modesty/USER.md ...]",
                )
            } else {
                cap_prompt_section(
                    user_trimmed,
                    2_048,
                    "[... truncated; full text at ~/.modesty/USER.md ...]",
                )
            };
            sections.push(format!(
                "## User Profile (`~/.modesty/USER.md`)\n{user_body}"
            ));
        }
        let data_dir = self.data_dir_path();
        let firm_orders_md = read_orders_md_capped(&firm_orders_md_path(&data_dir));
        if !firm_orders_md.is_empty() {
            let firm_body = if lean_cold_start {
                cap_prompt_section(
                    &firm_orders_md,
                    4_096,
                    "[... truncated; full text at ~/.modesty/orders.firm.md ...]",
                )
            } else {
                cap_prompt_section(
                    &firm_orders_md,
                    8_192,
                    "[... truncated; full text at ~/.modesty/orders.firm.md ...]",
                )
            };
            sections.push(format!(
                "## Firm General Orders (`orders.firm.md` — immutable)\n{firm_body}"
            ));
        }
        let owner_orders_md = read_orders_md_capped(&orders_md_path(&data_dir));
        if !owner_orders_md.is_empty() {
            let orders_body = if lean_cold_start && owner_orders_md.len() > 512 {
                format!(
                    "General Orders active at ~/.modesty/ORDERS.md ({} bytes).",
                    owner_orders_md.len()
                )
            } else if lean_cold_start {
                owner_orders_md
            } else {
                cap_prompt_section(
                    &owner_orders_md,
                    2_048,
                    "[... truncated; full text at ~/.modesty/ORDERS.md ...]",
                )
            };
            sections.push(format!(
                "## General Orders (`~/.modesty/ORDERS.md`)\n{orders_body}"
            ));
        }
        let memory_clean = strip_generated_prompt_sections(memory.trim());
        if !memory_clean.is_empty() {
            let memory_body = if lean_cold_start && memory_clean.len() > 512 {
                match (has_callable("read_file"), has_callable("hindsight_recall")) {
                    (true, true) => format!(
                        "`~/.modesty/MEMORY.md` ({} bytes) available via `read_file` / `hindsight_recall`.",
                        memory_clean.len()
                    ),
                    (false, true) => format!(
                        "`~/.modesty/MEMORY.md` ({} bytes) available via `hindsight_recall`.",
                        memory_clean.len()
                    ),
                    (true, false) => format!(
                        "`~/.modesty/MEMORY.md` ({} bytes) available via `read_file`.",
                        memory_clean.len()
                    ),
                    (false, false) => format!("`~/.modesty/MEMORY.md` ({} bytes).", memory_clean.len()),
                }
            } else if lean_cold_start {
                memory_clean
            } else {
                cap_prompt_section(
                    &memory_clean,
                    MEMORY_ALWAYS_READ,
                    "[... truncated; full text at ~/.modesty/MEMORY.md ...]",
                )
            };
            sections.push(format!(
                "## Persistent Memory (`~/.modesty/MEMORY.md`)\n{memory_body}"
            ));
        }
        // Module 4: Deterministic per-repo rules (MODESTY.md / AGENTS.md / .modesty/rules.md)
        if let Some((rule_path, rules)) = load_repo_rules(Path::new(&self.config.cwd)) {
            let rule_label = rule_path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "MODESTY.md".to_string());
            let pointer = format!("[... truncated; full text at {} ...]", rule_path.display());
            let rules_body = if lean_cold_start {
                cap_prompt_section(&rules, 4_600, &pointer)
            } else {
                cap_prompt_section(&rules, 6_144, &pointer)
            };
            sections.push(format!(
                "## Repository Rules (`{rule_label}`)\n{rules_body}"
            ));
        }
        // Module 4: Deterministic sorted 1-line skill catalog (full body loaded on demand via load_skill)
        if has_callable("load_skill") {
            let skill_reg = SkillRegistry::scan(&self.data_dir_path(), Path::new(&self.config.cwd));
            if !skill_reg.is_empty() {
                let raw_skills = skill_reg.render_catalog();
                let skills_body = if lean_cold_start {
                    cap_prompt_section(
                        &raw_skills,
                        2_048,
                        "[... truncated; call load_skill(name=\"...\") or inspect ~/.modesty/skills ...]",
                    )
                } else {
                    raw_skills
                };
                sections.push(format!(
                    "## Available Skills (call `load_skill` to read full instructions)\n{}",
                    skills_body
                ));
            }
        }
        // Deferred MCP plugin catalog (keeps base prompt lean while preserving KV cache determinism)
        let eager_list = self.effective_eager_plugins_for_scope(scope);
        let allowed_plugins = scope
            .filter(|s| !s.enabled_plugins.is_empty())
            .map(|s| s.enabled_plugins.as_slice());
        let deferred_catalog = {
            let plugins = self.plugins.lock().await;
            plugins.deferred_plugin_catalog(allowed_plugins, &eager_list)
        };
        if !deferred_catalog.is_empty() && has_callable("mcp_plugin") {
            let catalog_body = if lean_cold_start {
                cap_prompt_section(
                    &deferred_catalog,
                    2_048,
                    "[... truncated; call mcp_plugin(action=\"list\") to view all deferred plugins ...]",
                )
            } else {
                deferred_catalog
            };
            sections.push(format!(
                "## Available MCP Plugins (deferred — call `mcp_plugin(action=\"describe\", plugin=\"...\")` for tool schemas, then `mcp_plugin(action=\"call\", plugin=\"...\", tool=\"...\", arguments={{...}})`)\n{}",
                catalog_body
            ));
        }
        let hs_bank = scope
            .map(|s| s.hindsight_bank.as_str())
            .filter(|b| !b.trim().is_empty())
            .unwrap_or(&self.hindsight.bank);
        if let Some(sc) = scope {
            let mut scope_note = format!(
                "## Active Sovereign Scope: `{}` ({})\n- Hindsight bank: `{}`\n- RSI training export: {}",
                sc.name,
                sc.label,
                hs_bank,
                if sc.no_rsi_export { "LOCKED (no_rsi_export=true)" } else { "enabled" }
            );
            if !sc.allowed_roots.is_empty() {
                scope_note.push_str(&format!(
                    "\n- Allowed roots: {}",
                    sc.allowed_roots.join(", ")
                ));
            }
            if !sc.denied_subpaths.is_empty() {
                scope_note.push_str(&format!(
                    "\n- Denied subpaths: {}",
                    sc.denied_subpaths.join(", ")
                ));
            }
            sections.push(scope_note);
        }
        // Without these lines nothing tells the model that other chats can be read. The short
        // prompts have them only in the user's own chats: a peer or a bot need not know.
        let mut chat_lines: Vec<&str> = Vec::new();
        if (own_app_chat || !lean_cold_start)
            && (has_callable("search_session") || has_callable("describe_tool"))
        {
            chat_lines.push(EARLIER_CHATS_RULE);
        }
        if own_app_chat && (has_callable("other_work") || has_callable("describe_tool")) {
            chat_lines.push(OTHER_WORK_RULE);
        }
        if own_app_chat
            && crate::project_work::enabled(self)
            && (has_callable("project") || has_callable("describe_tool"))
        {
            chat_lines.push(PROJECT_RULE);
        }
        if lean_cold_start && !chat_lines.is_empty() {
            sections.push(format!("## Other Chats\n{}", chat_lines.join("\n")));
        }
        if !lean_cold_start {
            let memory_line = if self.hindsight.base_url.is_empty() {
                "- Hindsight long-term memory is not configured on this workstation (set `hindsight_url` to enable).".to_string()
            } else {
                let mut actions: Vec<&str> = Vec::new();
                if has_callable("hindsight_recall") {
                    actions.push("`hindsight_recall` to retrieve past facts");
                }
                match (
                    has_callable("memory_update"),
                    has_callable("hindsight_retain"),
                ) {
                    (true, true) => {
                        actions.push("`memory_update` / `hindsight_retain` to save durable facts")
                    }
                    (true, false) => actions.push("`memory_update` to save durable facts"),
                    (false, true) => actions.push("`hindsight_retain` to save durable facts"),
                    (false, false) => {}
                }
                if actions.is_empty() {
                    format!(
                        "- Hindsight long-term memory is active on `{}` (bank `{}`).",
                        self.hindsight.base_url, hs_bank
                    )
                } else {
                    format!(
                        "- Hindsight long-term memory is active on `{}` (bank `{}`): use {}.",
                        self.hindsight.base_url,
                        hs_bank,
                        actions.join(" and ")
                    )
                }
            };
            let mut ext_lines = vec![memory_line];
            // Unscoped sessions only: in-loop recall answers from unscoped material (the default
            // bank, unscoped sessions), which is the wrong place to send a scoped session first.
            if profile.is_tir && scope.is_none() {
                ext_lines.push(TIR_RECALL_FIRST_RULE.to_string());
            }
            ext_lines.extend(chat_lines.iter().map(ToString::to_string));
            if has_callable("describe_tool") && !base.contains("describe_tool") {
                ext_lines.push(
                    "- Call `describe_tool` for on-demand schemas of deferred built-in tools."
                        .to_string(),
                );
            }
            sections.push(format!(
                "## Extended Tools & Memory\n{}",
                ext_lines.join("\n")
            ));
        }
        sections.join("\n\n")
    }

    /// What Modesty knows, for a place that answers without her tools: her voice, the user, the
    /// orders and her memory, from the same files and with the same caps as the full prompt.
    /// `question` is also looked up in long-term memory. Nothing is written.
    pub async fn knowledge_without_tools(&self, question: &str) -> String {
        const CUT: &str = "[... truncated ...]";
        let data_dir = self.data_dir_path();
        let memory = strip_generated_prompt_sections(self.read_memory_file("MEMORY.md").trim());
        let mut sections: Vec<String> = [
            ("Your voice", self.read_memory_file("SOUL.md"), 2_048),
            ("The user", self.read_memory_file("USER.md"), 2_048),
            (
                "Firm orders",
                read_orders_md_capped(&firm_orders_md_path(&data_dir)),
                8_192,
            ),
            (
                "General orders",
                read_orders_md_capped(&orders_md_path(&data_dir)),
                2_048,
            ),
            ("What you remember", memory, 3_072),
        ]
        .into_iter()
        .filter(|(_, text, _)| !text.trim().is_empty())
        .map(|(title, text, cap)| {
            format!("## {title}\n{}", cap_prompt_section(text.trim(), cap, CUT))
        })
        .collect();
        if !self.hindsight.base_url.is_empty() {
            let query: String = question.chars().take(500).collect();
            if let Some(found) = self.hindsight.recall_for_turn(query).await {
                if !found.trim().is_empty() && found != crate::memory::NO_MEMORIES_FOUND {
                    sections.push(format!("## Found in long-term memory\n{found}"));
                }
            }
        }
        sections.join("\n\n")
    }

    /// Read-only snapshot of the exact frozen system prompt, pinned guardrails, and active
    /// tool specs used by offline/live RSI eval gating without mutating runtime state.
    pub async fn rsi_prompt_spec(
        &self,
        model_override: Option<&str>,
        harness_override: Option<HarnessMode>,
        include_pinned_guardrails: bool,
    ) -> RsiPromptSpec {
        let model = match model_override.map(str::trim).filter(|s| !s.is_empty()) {
            Some(m) => m.to_string(),
            None => self.active_model().await,
        };
        let harness_mode = match harness_override {
            Some(m) => m,
            None => self.active_harness_mode().await,
        };
        let profile = self.basalt.model_profile(&model);
        let pinned_guardrails_block = if !profile.is_cloud && include_pinned_guardrails {
            self.load_pinned_guardrails_block()
        } else {
            None
        };
        let base_system_prompt = self
            .compose_system_prompt_with_options(None, &profile, None, Some(harness_mode), false)
            .await;
        let system_prompt = if !profile.is_cloud && include_pinned_guardrails {
            self.compose_system_prompt_with_options(None, &profile, None, Some(harness_mode), true)
                .await
        } else {
            base_system_prompt.clone()
        };
        let tools = self
            .turn_tool_specs_for_profile_with_mode(
                None,
                false,
                false,
                false,
                &profile,
                Some(harness_mode),
            )
            .await
            .into_owned();
        RsiPromptSpec {
            model,
            harness_mode,
            is_cloud: profile.is_cloud,
            is_tir: profile.is_tir,
            base_system_prompt,
            system_prompt,
            pinned_guardrails_block,
            tools,
        }
    }

    /// Return a deterministic message-0 system prompt frozen for the lifetime of `session_id`
    /// (plus any mid-session `MEMORY.md` delta to inject at the tail so Basalt's KV prefix
    /// cache stays hot across turns).
    #[cfg(test)]
    pub(crate) async fn session_system_prompt_and_memory_delta(
        &self,
        session_id: &str,
        scope: Option<&ScopeDefinition>,
    ) -> (String, Option<String>) {
        let active_model = self.active_model().await;
        let profile = self.basalt.model_profile(&active_model);
        self.session_system_prompt_and_memory_delta_for_profile(session_id, scope, &profile)
            .await
    }

    pub(crate) async fn session_system_prompt_and_memory_delta_for_profile(
        &self,
        session_id: &str,
        scope: Option<&ScopeDefinition>,
        profile: &ModelProfile,
    ) -> (String, Option<String>) {
        let scope_name = scope.map(|s| s.name.clone());
        let own_app_chat = self.sessions.is_own_app_chat(session_id).await;
        let own_app_chat = own_app_chat.unwrap_or(false);
        let session_persona_prompt = self
            .sessions
            .get_session_persona(session_id)
            .await
            .ok()
            .flatten()
            .and_then(|name| persona_by_name(&name))
            .map(|p| p.system_prompt.to_string());
        let base_prompt = match session_persona_prompt.as_deref() {
            Some(p) => p.to_string(),
            None => self.live_system_prompt.read().await.clone(),
        };
        let minimal_mode = self.is_minimal_harness_for(profile).await;
        let lean_cold_start = self.is_lean_cold_start_for(profile).await;
        let mode_suffix = if minimal_mode {
            "minimal"
        } else if lean_cold_start {
            "lean"
        } else {
            "standard"
        };
        let mode_key = format!("{}:{mode_suffix}", profile.prompt_cache_key());
        let seq = self
            .session_prompt_seq
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);

        let cur_mem = self.read_memory_file("MEMORY.md");
        let cur_user = self.read_memory_file("USER.md");
        let cur_soul = self.read_memory_file("SOUL.md");
        // MOD-288: a frozen head is only valid for the exact scope definition and the
        // orders/repo-rules bytes compose baked into it — not just the scope name.
        let scope_fingerprint = scope
            .map(|s| serde_json::to_string(s).unwrap_or_else(|_| s.name.clone()))
            .unwrap_or_default();
        let head_inputs_fingerprint = {
            let dir = self.data_dir_path();
            let pinned_raw =
                std::fs::read_to_string(dir.join(PINNED_GUARDRAILS_FILE)).unwrap_or_default();
            let mut fp = format!(
                "{}\0{}\0{}",
                read_orders_md_capped(&firm_orders_md_path(&dir)),
                read_orders_md_capped(&orders_md_path(&dir)),
                pinned_raw
            );
            if let Some((_, rules)) = load_repo_rules(Path::new(&self.config.cwd)) {
                fp.push('\0');
                fp.push_str(&rules);
            }
            if own_app_chat {
                fp.push_str("\0own-app");
            }
            fp
        };

        self.load_saved_prompt_pins(session_id).await;
        let saved = self
            .session_prompt_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(session_id)
            .and_then(|entry| entry.saved_pins.take());
        if let Some(saved) = saved {
            if let Some((head_memory, seen_memory)) = saved.memory_texts(&cur_mem) {
                let head = self
                    .compose_system_prompt_with_memory(
                        scope,
                        profile,
                        session_persona_prompt.as_deref(),
                        None,
                        true,
                        HeadContext {
                            memory: head_memory,
                            own_app_chat,
                        },
                    )
                    .await;
                if sha256_bytes(head.as_bytes()) == saved.head_sha256 {
                    let mut map = self
                        .session_prompt_cache
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    if let Some(entry) = map.get_mut(session_id) {
                        entry.system_prompt = head;
                        entry.last_seen_memory_md = seen_memory.to_string();
                        entry.head_memory_len = saved.memory_head_len;
                        entry.user_md_snapshot = cur_user.clone();
                        entry.soul_md_snapshot = cur_soul.clone();
                        entry.scope_name = scope_name.clone();
                        entry.scope_fingerprint = scope_fingerprint.clone();
                        entry.head_inputs_fingerprint = head_inputs_fingerprint.clone();
                        entry.base_prompt = base_prompt.clone();
                        entry.model_mode_key = mode_key.clone();
                        entry.injected_tail_notes = saved.tail_notes;
                        entry.pinned_user_stamps = saved.user_stamps;
                        entry.suppressed_unchanged_tail_note = saved.suppressed_tail_note;
                        entry.last_tail_sections = saved.tail_sections;
                    }
                }
            }
        }

        let cached_outcome = {
            let mut map = self
                .session_prompt_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = map.get_mut(session_id) {
                if !entry.system_prompt.is_empty()
                    && entry.scope_name == scope_name
                    && entry.scope_fingerprint == scope_fingerprint
                    && entry.head_inputs_fingerprint == head_inputs_fingerprint
                    && entry.base_prompt == base_prompt
                    && entry.model_mode_key == mode_key
                    && entry.user_md_snapshot.trim() == cur_user.trim()
                    && entry.soul_md_snapshot.trim() == cur_soul.trim()
                {
                    match classify_memory_transition(&entry.last_seen_memory_md, &cur_mem) {
                        MemoryTransition::Unchanged => {
                            entry.last_used_seq = seq;
                            Some((entry.system_prompt.clone(), None))
                        }
                        MemoryTransition::SafeAppend(appended) => {
                            let delta = format!("## Memory Updates (mid-session)\n{appended}");
                            entry.last_seen_memory_md = cur_mem.clone();
                            entry.last_used_seq = seq;
                            Some((entry.system_prompt.clone(), Some(delta)))
                        }
                        MemoryTransition::DestructiveRebuild => None,
                    }
                } else {
                    None
                }
            } else {
                None
            }
        };

        if let Some(result) = cached_outcome {
            return result;
        }

        let sys_prompt = self
            .compose_system_prompt_with_memory(
                scope,
                profile,
                session_persona_prompt.as_deref(),
                None,
                true,
                HeadContext {
                    memory: &cur_mem,
                    own_app_chat,
                },
            )
            .await;
        {
            let mut map = self
                .session_prompt_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let (preserved_flags, live_plan_goal) = map
                .get(session_id)
                .map(|e| (e.frozen_tool_flags, e.live_plan_goal))
                .unwrap_or_default();
            map.insert(
                session_id.to_string(),
                FrozenSessionPrompt {
                    system_prompt: sys_prompt.clone(),
                    head_memory_len: cur_mem.trim().len(),
                    last_seen_memory_md: cur_mem,
                    user_md_snapshot: cur_user,
                    soul_md_snapshot: cur_soul,
                    scope_name,
                    scope_fingerprint,
                    head_inputs_fingerprint,
                    base_prompt,
                    model_mode_key: mode_key,
                    last_used_seq: seq,
                    frozen_tool_flags: preserved_flags,
                    live_plan_goal,
                    ..FrozenSessionPrompt::default()
                },
            );
            evict_oldest_session_prompt(&mut map);
        }
        (sys_prompt, None)
    }

    /// Latch situational tool-surface flags `(has_plan, has_goal, has_open_loops)` on the
    /// session's first turn and return the frozen tuple on every subsequent turn until the
    /// session prompt cache is explicitly invalidated (e.g. via `/plan` or `/goal`).
    pub(crate) async fn session_frozen_tool_flags(
        &self,
        session_id: &str,
        live_plan: bool,
        live_goal: bool,
        live_loops: bool,
    ) -> (bool, bool, bool) {
        self.load_saved_prompt_pins(session_id).await;
        let seq = self
            .session_prompt_seq
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut map = self
            .session_prompt_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = map.get_mut(session_id) {
            entry.last_used_seq = seq;
            entry.live_plan_goal = (live_plan, live_goal);
            if let Some(flags) = entry.frozen_tool_flags {
                return flags;
            }
            // Keep the flags from before a restart, unless a plan or goal came or went since.
            if let Some(flags) = entry
                .saved_pins
                .as_ref()
                .filter(|saved| saved.live_plan_goal == entry.live_plan_goal)
                .and_then(|saved| saved.tool_flags)
            {
                entry.frozen_tool_flags = Some(flags);
                return flags;
            }
            let latched = (live_plan, live_goal, live_loops);
            entry.frozen_tool_flags = Some(latched);
            return latched;
        }
        let latched = (live_plan, live_goal, live_loops);
        map.insert(
            session_id.to_string(),
            FrozenSessionPrompt {
                last_used_seq: seq,
                frozen_tool_flags: Some(latched),
                live_plan_goal: (live_plan, live_goal),
                ..FrozenSessionPrompt::default()
            },
        );
        evict_oldest_session_prompt(&mut map);
        latched
    }

    /// Read back pins saved before a restart (or before this session was evicted) into a
    /// placeholder entry. `session_system_prompt_and_memory_delta_for_profile` applies them
    /// once it has confirmed that the system prompt is still the same.
    async fn load_saved_prompt_pins(&self, session_id: &str) {
        let is_cached = || {
            self.session_prompt_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains_key(session_id)
        };
        if is_cached() {
            return;
        }
        let saved = match self.sessions.load_prompt_pins(session_id).await {
            Ok(Some(raw)) => serde_json::from_str::<SavedPromptPins>(&raw).map_err(Into::into),
            Ok(None) => return,
            Err(e) => Err(e),
        };
        match saved {
            Ok(saved) => {
                let seq = self
                    .session_prompt_seq
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let mut map = self
                    .session_prompt_cache
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                map.entry(session_id.to_string())
                    .or_insert_with(|| FrozenSessionPrompt {
                        last_used_seq: seq,
                        saved_pins: Some(saved),
                        ..FrozenSessionPrompt::default()
                    });
                evict_oldest_session_prompt(&mut map);
            }
            Err(e) => tracing::warn!(
                session_id,
                "saved prompt pins not readable, the engine will read this chat again: {e:#}"
            ),
        }
    }

    /// Save this session's pins so a restarted gateway sends earlier messages unchanged.
    /// A failure only costs prompt reuse after a restart, so it is logged and the turn goes on.
    pub(crate) async fn save_session_prompt_pins(&self, session_id: &str) {
        let saved = {
            let map = self
                .session_prompt_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            match map.get(session_id) {
                Some(entry) if !entry.system_prompt.is_empty() => SavedPromptPins::from(entry),
                _ => return,
            }
        };
        let result = match serde_json::to_string(&saved) {
            Ok(raw) => self.sessions.save_prompt_pins(session_id, raw).await,
            Err(e) => Err(e.into()),
        };
        if let Err(e) = result {
            tracing::warn!(session_id, "prompt pins not saved: {e:#}");
        }
    }

    /// Clear pinned tail notes and user stamps after a compaction snapshot is saved so
    /// already-baked pins are not re-injected out of range on Turn `T+1`, while retaining
    /// `last_baked_tail_note` to suppress duplicate re-injection when the note is unchanged.
    pub(crate) fn reset_session_prefix_pins(
        &self,
        session_id: &str,
        last_baked_tail_note: Option<String>,
    ) {
        let mut map = self
            .session_prompt_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = map.get_mut(session_id) {
            entry.injected_tail_notes.clear();
            entry.pinned_user_stamps.clear();
            if last_baked_tail_note.is_none() {
                entry.last_tail_sections.clear();
            }
            entry.suppressed_unchanged_tail_note = last_baked_tail_note;
        }
    }

    /// Pin any *new* dynamic tail context note at `insert_idx` in `session_prompt_cache`
    /// and return all pinned `(history_idx, content)` notes for this session in order.
    ///
    /// Why: injecting an ephemeral note before the current user turn and dropping it on the
    /// next turn shifts every subsequent token and invalidates Barbatos's recurrent `conv_snap`
    /// prefix cache. Pinning previously injected notes at their original history index and
    /// deduplicating persistent sections (`goal`, `plan`, `open_loops`) independently from
    /// transient alerts keeps the prompt strictly append-only with zero duplicate blocks.
    pub(crate) fn resolve_pinned_tail_notes(
        &self,
        session_id: &str,
        history_len: usize,
        insert_idx: usize,
        candidate_note: Option<String>,
    ) -> Vec<(usize, String)> {
        let mut map = self
            .session_prompt_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let Some(entry) = map.get_mut(session_id) else {
            return candidate_note
                .map(|note| vec![(insert_idx, note)])
                .unwrap_or_default();
        };
        // If history was rewound/truncated (e.g. undo checkpoint), discard out-of-range pins
        // and reset section tracking so rewound turns receive fresh context.
        let before_len = entry.injected_tail_notes.len();
        entry
            .injected_tail_notes
            .retain(|(idx, _)| *idx <= history_len);
        if entry.injected_tail_notes.len() < before_len {
            entry.last_tail_sections.clear();
        }
        if let Some(note) = candidate_note {
            if let Some(delta) = dedupe_structured_tail_note(&note, &mut entry.last_tail_sections) {
                if let Some(emitted) = delta {
                    entry.injected_tail_notes.push((insert_idx, emitted));
                    entry.suppressed_unchanged_tail_note = None;
                }
            } else {
                let unchanged = entry
                    .injected_tail_notes
                    .last()
                    .map(|(_, prev)| prev)
                    .or(entry.suppressed_unchanged_tail_note.as_ref())
                    == Some(&note);
                if !unchanged {
                    entry.injected_tail_notes.push((insert_idx, note));
                    entry.suppressed_unchanged_tail_note = None;
                }
            }
        }
        entry.injected_tail_notes.clone()
    }

    /// True if this chat has no active goal, but the last goal note the model reads in it still
    /// names one. Notes stay where they are to keep the prompt append-only, also after a
    /// compaction has copied them into `history`, so the end of a goal needs a note of its own.
    pub(crate) fn goal_note_outdated(
        &self,
        session_id: &str,
        history: &[modesty_llm::ChatMessage],
    ) -> bool {
        if self.has_active_goal(session_id) {
            return false;
        }
        let map = self
            .session_prompt_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let pinned = map
            .get(session_id)
            .map_or(&[][..], |entry| entry.injected_tail_notes.as_slice());
        let last_goal_block = pinned
            .iter()
            .rev()
            .filter(|(idx, _)| *idx <= history.len())
            .map(|(_, note)| note)
            .chain(
                history
                    .iter()
                    .rev()
                    .filter(|m| m.role == "user")
                    .map(|m| &m.content),
            )
            .filter(|note| note.starts_with("[Session Context Update"))
            .find_map(|note| {
                split_tail_note_blocks(note)
                    .into_iter()
                    .rfind(|block| persistent_tail_section_key(block) == Some("goal"))
            });
        last_goal_block.is_some_and(|block| !block.starts_with(GOAL_ENDED_HEADING))
    }

    /// Pin a `<turn-clock>` chronoception stamp onto user message index `target_idx` in
    /// `session_prompt_cache` and return all pinned `(history_idx, stamp)` pairs for this
    /// session. Keeps the prompt strictly append-only across turns (100% KV prefix cache reuse)
    /// without persisting synthetic clock tags into `sessions.db`.
    pub(crate) fn resolve_pinned_user_stamps(
        &self,
        session_id: &str,
        history_len: usize,
        target_idx: usize,
        new_stamp: Option<String>,
    ) -> Vec<(usize, String)> {
        let mut map = self
            .session_prompt_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let Some(entry) = map.get_mut(session_id) else {
            return new_stamp.map(|s| vec![(target_idx, s)]).unwrap_or_default();
        };
        entry
            .pinned_user_stamps
            .retain(|(idx, _)| *idx < history_len);
        if let Some(stamp) = new_stamp {
            if !entry
                .pinned_user_stamps
                .iter()
                .any(|(idx, _)| *idx == target_idx)
            {
                entry.pinned_user_stamps.push((target_idx, stamp));
            }
        }
        entry.pinned_user_stamps.clone()
    }

    /// Build compact dynamic tail context (Active Goal, Active Plan, mid-session MEMORY.md delta,
    /// and actionable TIR bypass warnings) injected near the tail of the message list rather than
    /// mutating message 0. Routine turn-by-turn tool telemetry is NOT injected here because
    /// mutating it every turn breaks prefix KV caching (models use `session_stats` on demand).
    #[cfg(test)]
    pub(crate) fn build_dynamic_tail_context(
        &self,
        session_id: &str,
        memory_delta: Option<&str>,
    ) -> Option<String> {
        self.build_dynamic_tail_context_for_profile(session_id, memory_delta, true)
    }

    #[cfg(test)]
    pub(crate) fn build_dynamic_tail_context_for_profile(
        &self,
        session_id: &str,
        memory_delta: Option<&str>,
        is_tir_model: bool,
    ) -> Option<String> {
        self.build_dynamic_tail_context_with_loops(
            session_id,
            memory_delta,
            is_tir_model,
            &[],
            false,
        )
    }

    pub(crate) fn build_dynamic_tail_context_with_loops(
        &self,
        session_id: &str,
        memory_delta: Option<&str>,
        is_tir_model: bool,
        open_loops: &[crate::store::OpenLoop],
        goal_note_outdated: bool,
    ) -> Option<String> {
        let mut sections: Vec<String> = Vec::new();
        // Owner name for the goal/plan surfaces below: read from USER.md,
        // never hardcoded — a gateway provisioned for someone else is not
        // the first owner's, and its prompt must not say so.
        let owner = self.owner_first_name();
        let owner_subject = owner.as_deref().unwrap_or("The user");
        let owner_object = owner.as_deref().unwrap_or("the user");
        match self.load_goal(session_id) {
            Some(g) if g.status == "active" => {
                let mut note = format!(
                    "## Active Goal\n{}\n\nThis is {}'s goal for this chat. Advance it whenever the work naturally connects, and log meaningful progress with the goal_update tool (brief notes). Only {} closes a goal; never mark it done yourself.",
                    g.text, owner_object, owner_object
                );
                if !g.log.is_empty() {
                    note.push_str("\n\nRecent progress:");
                    let tail: Vec<&GoalLogEntry> = g.log.iter().rev().take(5).collect();
                    for e in tail.iter().rev() {
                        note.push_str(&format!("\n- {}", e.note));
                    }
                }
                sections.push(note);
            }
            _ if goal_note_outdated => sections.push(format!(
                "{GOAL_ENDED_HEADING}\nThis chat has no goal now. Ignore every goal noted earlier in it."
            )),
            _ => {}
        }
        if let Some(p) = self.load_plan(session_id) {
            if p.mode == "drafting" {
                sections.push(format!(
                    "## Plan Mode: Drafting\n{} asked for a plan for: {}\nCall plan_set with the concrete steps (short imperative steps, in order), then present the plan as a markdown task list and tell {} to say /plan go to execute it. Do NOT start executing in this turn, and do not call any other tools.",
                    owner_subject, p.task, owner_object
                ));
            } else if p.mode == "executing" {
                sections.push(format!(
                    "## Active Plan (approved by {} \u{2014} execute it)\nTask: {}\n\n{}\n\nWork the steps in order. Call plan_step when you start a step (status active) and when you finish it (done). If a step cannot be done, mark it skipped and explain why in your reply. When every step is done or skipped, summarize the outcome.",
                    owner_object,
                    p.task,
                    Self::render_plan_checklist(&p)
                ));
            }
        }
        if !open_loops.is_empty() {
            let mut loop_sec = String::from(
                "## Open Loops (background reference — do NOT call `loop_track` unless the user asks about tasks/open loops or explicitly resolves one)",
            );
            for l in open_loops.iter().take(3) {
                let due = l
                    .due_at
                    .as_deref()
                    .map(|d| format!(" · due {}", &d[..d.len().min(10)]))
                    .unwrap_or_default();
                loop_sec.push_str(&format!(
                    "\n- [{}] {} ({}{})",
                    l.priority, l.title, l.kind, due
                ));
            }
            sections.push(loop_sec);
        }
        if is_tir_model {
            if let Some(tir_warning) = self.format_tir_bypass_warning_tail(session_id) {
                sections.push(tir_warning);
            }
        }
        if let Some(delta) = memory_delta {
            if !delta.trim().is_empty() {
                sections.push(delta.trim().to_string());
            }
        }
        if sections.is_empty() {
            None
        } else {
            Some(format!(
                "[Session Context Update — injected at tail to preserve prefix KV cache]\n\n{}",
                sections.join("\n\n")
            ))
        }
    }

    /// Emit a compact TIR routing warning only when the session has recorded one or more
    /// `tir_bypass_burst` turns (8+ outer calls with 0 native TIR hops). Normal turns emit `None`
    /// so no synthetic tail message churns the KV prefix cache.
    pub(crate) fn format_tir_bypass_warning_tail(&self, session_id: &str) -> Option<String> {
        let turns = self.rsi.session_turns(session_id, 20).ok()?;
        let bypass_bursts = turns
            .iter()
            .filter(|t| t.anomaly_tags.iter().any(|tag| tag == "tir_bypass_burst"))
            .count();
        if bypass_bursts >= 2 {
            Some(format!(
                "## TIR Routing Directive (MANDATORY)\nThis session has recorded {bypass_bursts} `tir_bypass_burst` turn(s) where 8+ outer tool calls bypassed native TIR. For all read-only file inspection, search, git/service checks, and recall, emit native TIR calls (`fs_inspect`, `read_file`, `search_files`, `sys_probe`, `kb_recall`) — in parallel when inspecting multiple items — rather than chaining `;`/`&&` shell commands in `terminal`. Reserve outer `terminal` strictly for mutations or external commands."
            ))
        } else if bypass_bursts == 1 {
            Some(
                "## TIR Routing Note\nA recent turn in this session hit `tir_bypass_burst` (8+ outer calls with 0 TIR hops). Prefer native TIR / read-only tools (`fs_inspect`, `read_file`, `search_files`, `sys_probe`, `kb_recall`) — or parallel read-only calls — instead of chained `terminal` commands."
                    .to_string(),
            )
        } else {
            None
        }
    }

    /// Format a compact, verified summary of completed prior turns' native TIR hops vs outer
    /// harness tool calls from `rsi.db`. Kept available for on-demand telemetry / unit tests.
    #[cfg(test)]
    pub(crate) fn format_session_telemetry_tail(
        &self,
        session_id: &str,
        is_tir_model: bool,
    ) -> Option<String> {
        let turns = self.rsi.session_turns(session_id, 20).ok()?;
        if turns.is_empty() {
            return None;
        }
        let mut total_tir: usize = 0;
        let mut total_outer: u64 = 0;
        let mut total_rollbacks: u32 = 0;
        let mut total_folds: u32 = 0;
        let mut bypass_bursts: usize = 0;
        let mut by_tool: std::collections::BTreeMap<String, usize> =
            std::collections::BTreeMap::new();
        for t in &turns {
            total_tir += t.tir_hops.len();
            total_outer += t.client_tool_calls as u64;
            total_rollbacks += t.kv_rollbacks;
            total_folds += t.kv_folds;
            if t.anomaly_tags.iter().any(|tag| tag == "tir_bypass_burst") {
                bypass_bursts += 1;
            }
            for h in &t.tir_hops {
                *by_tool.entry(h.tool.clone()).or_insert(0) += 1;
            }
        }
        if total_tir == 0 && total_outer == 0 {
            return None;
        }
        let tool_breakdown = if by_tool.is_empty() {
            String::new()
        } else {
            let parts: Vec<String> = by_tool.iter().map(|(k, v)| format!("{k}:{v}")).collect();
            format!(" ({})", parts.join(", "))
        };
        let mut kv_extra = String::new();
        if total_rollbacks > 0 || total_folds > 0 {
            kv_extra = format!(" | KV rollbacks:{total_rollbacks}, folds:{total_folds}");
        }
        let mut out = format!(
            "## Session Tool Telemetry (verified from rsi.db, prior completed turns)\nTotals across {} prior turn(s): {} native TIR hop(s){} | {} outer harness tool call(s){}",
            turns.len(),
            total_tir,
            tool_breakdown,
            total_outer,
            kv_extra
        );
        let skip = turns.len().saturating_sub(8);
        for (idx, t) in turns.iter().enumerate().skip(skip) {
            let mut per_tool: std::collections::BTreeMap<&str, usize> =
                std::collections::BTreeMap::new();
            for h in &t.tir_hops {
                *per_tool.entry(h.tool.as_str()).or_insert(0) += 1;
            }
            let detail = if per_tool.is_empty() {
                String::new()
            } else {
                let parts: Vec<String> = per_tool.iter().map(|(k, v)| format!("{k}:{v}")).collect();
                format!(" ({})", parts.join(", "))
            };
            out.push_str(&format!(
                "\n- Turn {}: {} TIR{}, {} outer",
                idx + 1,
                t.tir_hops.len(),
                detail,
                t.client_tool_calls
            ));
        }
        out.push_str("\n(Prior turns' raw reasoning_content is folded for KV efficiency; use the `session_stats` tool for per-hop latencies, KV cache hit rates, or other sessions.)");
        if is_tir_model && bypass_bursts >= 1 {
            if bypass_bursts >= 2 {
                out.push_str(&format!(
                    "\n\n## TIR Routing Directive (MANDATORY)\nThis session has recorded {bypass_bursts} `tir_bypass_burst` turn(s) where 8+ outer tool calls bypassed native TIR. For all read-only file inspection, search, git/service checks, and recall, emit native TIR calls (`fs_inspect`, `read_file`, `search_files`, `sys_probe`, `kb_recall`) — in parallel when inspecting multiple items — rather than chaining `;`/`&&` shell commands in `terminal`. Reserve outer `terminal` strictly for mutations or external commands."
                ));
            } else {
                out.push_str(
                    "\n\n## TIR Routing Note\nA recent turn in this session hit `tir_bypass_burst` (8+ outer calls with 0 TIR hops). Prefer native TIR / read-only tools (`fs_inspect`, `read_file`, `search_files`, `sys_probe`, `kb_recall`) — or parallel read-only calls — instead of chained `terminal` commands."
                );
            }
        }
        Some(out)
    }
}

/// Truncate `text` at a UTF-8 char boundary <= `max_bytes`, preferring a clean
/// newline or whitespace boundary near the limit so prompt sections never end mid-word,
/// and appending `pointer` if truncated.
pub(crate) fn cap_prompt_section(text: &str, max_bytes: usize, pointer: &str) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let hard_end = text.floor_char_boundary(max_bytes);
    let slice = &text[..hard_end];
    let min_keep = (hard_end * 3) / 4;
    let soft_end = slice
        .rfind('\n')
        .filter(|&pos| pos >= min_keep)
        .or_else(|| {
            slice
                .rfind(|c: char| c.is_whitespace())
                .filter(|&pos| pos >= min_keep)
        })
        .unwrap_or(hard_end);
    let head = text[..soft_end].trim_end();
    if pointer.is_empty() {
        head.to_string()
    } else if head.is_empty() {
        pointer.to_string()
    } else {
        format!("{head}\n{pointer}")
    }
}

/// The most one memory file may hold.
pub const MEMORY_FILE_LIMIT: usize = 32 * 1024;
/// How much of `MEMORY.md` is part of every chat. The rest is read when it is needed.
pub const MEMORY_ALWAYS_READ: usize = 3_072;

/// What became of lines from another assistant.
#[derive(Debug, Clone, Copy)]
pub struct ImportedMemories {
    pub added: usize,
    /// Were in the notes already, or came twice.
    pub known: usize,
    /// All notes still fit into every chat.
    pub always_read: bool,
}

/// Recall-first rule for TIR profiles: `kb_recall` runs inside the engine's streaming turn, so
/// asking for it up front costs one in-loop hop instead of an outer tool round after a first
/// thinking pass. Static text, so message 0 stays byte-stable for a given profile.
/// Points at the two tools that reach chats other than the current one. They are extended tools,
/// so without this line nothing in the prompt says that earlier chats can be read at all.
pub(crate) const EARLIER_CHATS_RULE: &str = "- Earlier chats are stored verbatim: `search_session` with `all_sessions=true` lists the chats that mention a query, and `read_session` with `session_id` reads one. Any full session id works.";

/// What a system prompt is built around, besides the scope and the model.
struct HeadContext<'a> {
    memory: &'a str,
    /// The user writes in this chat from one of their own apps.
    own_app_chat: bool,
}

/// Says what the `<other-work>` note is, and that the list can be read again.
pub(crate) const OTHER_WORK_RULE: &str = "- The user's other chats can work at the same time as this one. When they ask what is going on, or about work in another chat, call `other_work`: it lists what the other chats do now and what they finished. An `<other-work>` note under a message is the same list from when it was sent. `read_session` shows the details.";

/// Says when work belongs in a project.
pub(crate) const PROJECT_RULE: &str = "- Work that has several parts and that the user calls a project goes into `project`: helpers do it side by side, check each other, and go on when this chat is closed. Ask `project` how it stands before you answer about one.";

pub(crate) const TIR_RECALL_FIRST_RULE: &str = "- When the user refers to earlier work, a past decision, or something done together, make `kb_recall` (`source=\"all\"`, query from their words) your first call, in parallel with any other first reads. Skip it for greetings and self-contained requests; treat hits as possibly stale.";

pub(crate) fn lean_local_system_lead_for_tools(
    profile: &ModelProfile,
    callable_tool_names: &[&str],
) -> String {
    let has = |name: &str| callable_tool_names.contains(&name);
    let mut lines = vec!["You are Modesty, a local-first Rust agent harness.".to_string()];

    if profile.is_tir {
        let mut reads: Vec<&str> = vec![
            "`fs_inspect`",
            "`python_calc`",
            "`sandbox_shell`",
            "`sandbox_test`",
            "`sandbox_diff`",
            "`kb_recall`",
        ];
        for (name, formatted) in [
            ("read_file", "`read_file`"),
            ("search_files", "`search_files`"),
            ("hindsight_recall", "`hindsight_recall`"),
            ("sys_probe", "`sys_probe`"),
        ] {
            if has(name) {
                reads.push(formatted);
            }
        }
        let mut writes: Vec<&str> = Vec::new();
        if has("edit_file") {
            writes.push("`edit_file`");
        }
        if has("write_file") {
            writes.push("`write_file`");
        }
        let mut ops: Vec<String> = Vec::new();
        if !writes.is_empty() {
            ops.push(writes.join("/"));
        }
        if has("terminal") {
            ops.push("`terminal`".to_string());
        }
        let ops_tail = if ops.is_empty() {
            String::new()
        } else {
            format!("; use {} for edits/commands", ops.join(" and "))
        };
        lines.push(format!(
            "Prefer parallel read-only/TIR calls ({}){ops_tail}.",
            reads.join(", ")
        ));
        lines.push(tool_adapt::TIR_RECALL_FIRST_RULE_LEAN.to_string());
    } else {
        let mut used: Vec<&str> = Vec::new();
        for (name, formatted) in [
            ("read_file", "`read_file`"),
            ("search_files", "`search_files`"),
            ("list_dir", "`list_dir`"),
            ("edit_file", "`edit_file`"),
            ("write_file", "`write_file`"),
            ("terminal", "`terminal`"),
            ("hindsight_recall", "`hindsight_recall`"),
        ] {
            if has(name) {
                used.push(formatted);
            }
        }
        if !used.is_empty() {
            lines.push(format!(
                "Use {} for workspace and memory work.",
                used.join(", ")
            ));
        }
    }

    let mut action_parts: Vec<&str> = Vec::new();
    if has("self_rebuild") {
        action_parts.push(
            "To change your own harness or engine, load the skill `self-evolve`; a checked change goes live with `self_rebuild` (never weaken safety/redaction/audit).",
        );
    }
    if has("file_attach") {
        action_parts.push("Share files via `file_attach`.");
    }
    match (has("web_search"), has("web_fetch")) {
        (true, true) => {
            action_parts
                .push("Use `web_search`/`web_fetch` for external facts when allowed by scope.");
        }
        (true, false) => {
            action_parts.push("Use `web_search` for external facts when allowed by scope.");
        }
        (false, true) => {
            action_parts.push("Use `web_fetch` for external facts when allowed by scope.");
        }
        (false, false) => {}
    }
    if !action_parts.is_empty() {
        lines.push(action_parts.join(" "));
    }
    lines.push(
        "Authority: safety > turn > General Orders > goals. Verify with real tool output."
            .to_string(),
    );
    if has("describe_tool") {
        lines.push(
            "Call `describe_tool` for on-demand schemas of deferred built-in tools.".to_string(),
        );
    }
    lines.join("\n")
}

/// Strip local-TIR routing guardrails (e.g. `RSI Learned Routing & Tool Guardrails`) from
/// `SOUL.md` when running in minimal / Freehand mode on frontier cloud models so local-model
/// crutches do not contradict minimal-mode shell-first execution.
fn strip_local_routing_guardrails(raw: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    let mut skipping = false;
    for line in raw.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("RSI Learned Routing")
            || trimmed.starts_with("## RSI Learned Routing")
            || trimmed.starts_with("### RSI Learned Routing")
        {
            skipping = true;
            continue;
        }
        if skipping {
            // Stop skipping if a new top-level markdown heading starts.
            if trimmed.starts_with("## ") || trimmed.starts_with("# ") {
                skipping = false;
            } else {
                continue;
            }
        }
        out.push(line);
    }
    out.join("\n").trim().to_string()
}

/// Strip auto-generated system-prompt catalog sections if they were ever accidentally pasted
/// into `MEMORY.md`, preventing duplicate Skills / MCP Plugins / Memory Integrations / Subagent
/// blocks from inflating every turn's prompt.
fn strip_generated_prompt_sections(raw: &str) -> String {
    const GENERATED_HEADERS: &[&str] = &[
        "## Available Skills (",
        "## Available MCP Plugins (",
        "## Memory & Device Integrations",
        "## Subagent Delegation & Background Execution",
        "## Extended Tools & Memory",
    ];
    let mut out: Vec<&str> = Vec::new();
    let mut skipping = false;
    for line in raw.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("## ") {
            skipping = GENERATED_HEADERS.iter().any(|h| trimmed.starts_with(h));
        }
        if !skipping {
            out.push(line);
        }
    }
    out.join("\n").trim().to_string()
}

/// Parse the gateway owner's first name out of USER.md content.
/// Accepts a "- Name: <name> ..." line (the shape Morgan's gateway
/// carries) or the "# User Profile (<name>)" title (Jeff's gateway).
/// Returns None when the file names nobody.
fn parse_owner_first_name(user_md: &str) -> Option<String> {
    for line in user_md.lines() {
        let t = line.trim();
        if t.starts_with('#') {
            if let (Some(open), Some(close)) = (t.rfind('('), t.rfind(')')) {
                if close > open + 1 {
                    if let Some(first) = t[open + 1..close].split_whitespace().next() {
                        let cleaned = first
                            .trim_matches(|c: char| !c.is_alphabetic() && c != '-' && c != '\'');
                        if cleaned.chars().next().is_some_and(|c| c.is_alphabetic()) {
                            return Some(cleaned.to_string());
                        }
                    }
                }
            }
            continue;
        }
        let t = t.trim_start_matches('-').trim();
        let t = t.strip_prefix("**").unwrap_or(t).trim();
        if let Some(rest) = t.strip_prefix("Name:") {
            let rest = rest.trim_start_matches('*').trim();
            if let Some(first) = rest.split_whitespace().next() {
                let first =
                    first.trim_matches(|c: char| !c.is_alphanumeric() && c != '-' && c != '\'');
                if !first.is_empty() {
                    return Some(first.to_string());
                }
            }
        }
    }
    None
}

fn evict_oldest_session_prompt(map: &mut HashMap<String, FrozenSessionPrompt>) {
    if map.len() > MAX_COMPLETED_RECORDS {
        if let Some(oldest_key) = map
            .iter()
            .min_by_key(|(_, v)| v.last_used_seq)
            .map(|(k, _)| k.clone())
        {
            map.remove(&oldest_key);
        }
    }
}

impl From<&FrozenSessionPrompt> for SavedPromptPins {
    fn from(entry: &FrozenSessionPrompt) -> Self {
        let seen = entry.last_seen_memory_md.trim();
        Self {
            head_sha256: sha256_bytes(entry.system_prompt.as_bytes()),
            memory_seen_sha256: sha256_bytes(seen.as_bytes()),
            memory_seen_len: seen.len(),
            memory_head_len: entry.head_memory_len,
            tail_notes: entry.injected_tail_notes.clone(),
            user_stamps: entry.pinned_user_stamps.clone(),
            suppressed_tail_note: entry.suppressed_unchanged_tail_note.clone(),
            tail_sections: entry.last_tail_sections.clone(),
            tool_flags: entry.frozen_tool_flags,
            live_plan_goal: entry.live_plan_goal,
        }
    }
}

impl SavedPromptPins {
    /// Recover the `MEMORY.md` text baked into the head and the text last seen by the session.
    /// Both are prefixes of the current file as long as it was only appended to. Returns
    /// `None` after any other edit.
    fn memory_texts<'a>(&self, current: &'a str) -> Option<(&'a str, &'a str)> {
        let seen = current.trim().get(..self.memory_seen_len)?;
        let head = seen.get(..self.memory_head_len)?;
        (sha256_bytes(seen.as_bytes()) == self.memory_seen_sha256).then_some((head, seen))
    }
}

fn split_tail_note_blocks(body: &str) -> Vec<String> {
    let mut blocks: Vec<String> = Vec::new();
    for para in body.split("\n\n") {
        let trimmed = para.trim();
        if trimmed.is_empty() {
            continue;
        }
        let starts_new_section = trimmed.starts_with("## ")
            || trimmed.starts_with("[MEMORY.md")
            || trimmed.starts_with("[Conversational greeting")
            || trimmed.starts_with("[Direct visual inspection");
        if blocks.is_empty() || starts_new_section {
            blocks.push(trimmed.to_string());
        } else if let Some(last) = blocks.last_mut() {
            last.push_str("\n\n");
            last.push_str(trimmed);
        }
    }
    blocks
}

/// Heading of the note that ends the goal named by an earlier `## Active Goal` note.
const GOAL_ENDED_HEADING: &str = "## Active Goal: none";

fn persistent_tail_section_key(block: &str) -> Option<&'static str> {
    if block.starts_with("## Active Goal") {
        Some("goal")
    } else if block.starts_with("## Plan Mode:") || block.starts_with("## Active Plan") {
        Some("plan")
    } else if block.starts_with("## Open Loops") {
        Some("open_loops")
    } else {
        None
    }
}

/// Deduplicate structured `[Session Context Update ...]` tail notes section-by-section so
/// transient alerts (`MEMORY.md` delta, TIR warnings, fast-path hints) never cause unchanged
/// persistent sections (`goal`, `plan`, `open_loops`) to be re-injected on the same or next turn.
///
/// Returns `None` if `note` is not a structured tail update (caller falls back to exact dedup),
/// `Some(None)` if every section was unchanged, or `Some(Some(delta))` with only the new/changed
/// blocks.
fn dedupe_structured_tail_note(
    note: &str,
    last_sections: &mut HashMap<String, String>,
) -> Option<Option<String>> {
    if !note.starts_with("[Session Context Update") {
        return None;
    }
    let (header, body) = note.split_once("\n\n")?;
    let mut kept: Vec<String> = Vec::new();
    for block in split_tail_note_blocks(body) {
        if let Some(key) = persistent_tail_section_key(&block) {
            if last_sections.get(key).map(String::as_str) == Some(block.as_str()) {
                continue;
            }
            last_sections.insert(key.to_string(), block.clone());
            kept.push(block);
        } else {
            kept.push(block);
        }
    }
    if kept.is_empty() {
        Some(None)
    } else {
        Some(Some(format!("{header}\n\n{}", kept.join("\n\n"))))
    }
}

#[cfg(test)]
mod owner_name_tests {
    use super::parse_owner_first_name;

    #[test]
    fn parses_dash_name_line() {
        let md =
            "# User Profile\n\n- Name: Morgan (she/her) — confirmed directly by her, 2026-12-08\n";
        assert_eq!(parse_owner_first_name(md).as_deref(), Some("Morgan"));
    }

    #[test]
    fn parses_title_paren() {
        let md = "# User Profile (Jeff)\n\n- Role: Commander and owner\n";
        assert_eq!(parse_owner_first_name(md).as_deref(), Some("Jeff"));
    }

    #[test]
    fn nameless_is_none() {
        assert_eq!(parse_owner_first_name(""), None);
        assert_eq!(
            parse_owner_first_name("# User Profile\n\n- Role: Someone\n"),
            None
        );
    }

    #[test]
    fn strip_generated_prompt_sections_removes_pasted_catalog_blocks() {
        let raw = "# Memory Index\n\n## Tier 0\n- Rule 1\n\n## Available Skills (call `load_skill` to read full instructions)\n- foo\n\n## Available MCP Plugins (deferred — call `mcp_plugin`)\n- bar\n\n## Memory & Device Integrations\n- baz\n\n## Subagent Delegation & Background Execution\n- qux\n\n## Custom Tail\n- Keep me\n";
        let cleaned = super::strip_generated_prompt_sections(raw);
        assert!(cleaned.contains("## Tier 0"));
        assert!(cleaned.contains("- Rule 1"));
        assert!(cleaned.contains("## Custom Tail"));
        assert!(cleaned.contains("- Keep me"));
        assert!(!cleaned.contains("## Available Skills"));
        assert!(!cleaned.contains("## Available MCP Plugins"));
        assert!(!cleaned.contains("## Memory & Device Integrations"));
        assert!(!cleaned.contains("## Subagent Delegation"));
    }

    #[test]
    fn classify_memory_transition_distinguishes_unchanged_safe_append_and_destructive_edits() {
        use super::{classify_memory_transition, MemoryTransition};
        assert_eq!(
            classify_memory_transition("", ""),
            MemoryTransition::Unchanged
        );
        assert_eq!(
            classify_memory_transition("fact A\n", "  fact A  "),
            MemoryTransition::Unchanged
        );
        // Empty -> non-empty is a safe append (no prior fact invalidated).
        assert_eq!(
            classify_memory_transition("", "fact A"),
            MemoryTransition::SafeAppend("fact A")
        );
        // Appending on a new line is a safe append.
        assert_eq!(
            classify_memory_transition("fact A", "fact A\nfact B"),
            MemoryTransition::SafeAppend("fact B")
        );
        // Mutating an existing token ("80" -> "8080") without whitespace boundary is destructive!
        assert_eq!(
            classify_memory_transition("port=80", "port=8080"),
            MemoryTransition::DestructiveRebuild
        );
        // Replacing fact A with fact C is destructive.
        assert_eq!(
            classify_memory_transition("fact A", "fact C"),
            MemoryTransition::DestructiveRebuild
        );
        // Clearing/withdrawing fact A is destructive.
        assert_eq!(
            classify_memory_transition("fact A", ""),
            MemoryTransition::DestructiveRebuild
        );
        // Withdrawing previously appended fact B back to fact A is destructive.
        assert_eq!(
            classify_memory_transition("fact A\nfact B", "fact A"),
            MemoryTransition::DestructiveRebuild
        );
    }
}

#[derive(Debug, PartialEq, Eq)]
enum MemoryTransition<'a> {
    Unchanged,
    SafeAppend(&'a str),
    DestructiveRebuild,
}

/// Classify a mid-session `MEMORY.md` transition relative to the last snapshot seen by
/// this session. Only unchanged content and strict whitespace-delimited appends preserve
/// the frozen message-0 prefix; replacements, in-place token edits, and withdrawals force
/// a clean rebuild so stale facts are never hidden by prefix reuse.
fn classify_memory_transition<'a>(last_seen: &str, current: &'a str) -> MemoryTransition<'a> {
    let last = last_seen.trim();
    let cur = current.trim();
    if cur == last {
        return MemoryTransition::Unchanged;
    }
    if last.is_empty() {
        return MemoryTransition::SafeAppend(cur);
    }
    if let Some(rest) = cur.strip_prefix(last) {
        if rest.starts_with(char::is_whitespace) {
            let appended = rest.trim();
            if !appended.is_empty() {
                return MemoryTransition::SafeAppend(appended);
            }
        }
    }
    MemoryTransition::DestructiveRebuild
}

#[cfg(test)]
mod prompt_efficiency_tests {
    use super::*;
    use crate::config::{HarnessMode, ModestyConfig};
    use crate::tool_adapt::ModelProfile;
    use modesty_secrets::SecretVault;

    #[test]
    fn cap_prompt_section_respects_utf8_boundary_and_pointer() {
        let s = "hello world";
        assert_eq!(cap_prompt_section(s, 50, "ptr"), "hello world");

        let utf8 = "a🦀b";
        // 'a' is 1 byte, '🦀' is 4 bytes (bytes 1..5). Capping at 3 bytes must back up to 1.
        assert_eq!(cap_prompt_section(utf8, 3, "[more]"), "a\n[more]");

        // Prefer a clean whitespace/newline break near max_bytes instead of chopping mid-word.
        let prose =
            "First line stays intact.\nSecond sentence ends cleanly before cutoff_word_tail.";
        let capped = cap_prompt_section(prose, 68, "[more]");
        assert!(
            !capped.contains("cutoff_w"),
            "must not chop mid-word: {capped}"
        );
        assert!(capped.ends_with("before\n[more]"), "got: {capped}");
    }

    #[tokio::test]
    async fn standard_and_lean_cold_start_caps_and_lazy_pointers() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let repo_dir = tmp.path().join("repo");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&repo_dir).unwrap();

        let big_soul = format!(
            "# Soul\n{}\n## RSI Learned Routing & Tool Guardrails\n- old rule\n## End\n{}",
            "S".repeat(3000),
            "Z".repeat(500)
        );
        let big_user = format!("# User (Alex)\n{}", "U".repeat(3000));
        let big_firm = format!("# Firm Orders\n{}", "F".repeat(5000));
        let big_orders = format!("# Orders\n1. Verify edits.\n{}", "O".repeat(3000));
        let big_memory = format!("# Memory\n- Fact 1\n{}", "M".repeat(4000));
        let big_rules = format!("# Repo Rules\n{}", "R".repeat(6500));

        std::fs::write(data_dir.join("SOUL.md"), &big_soul).unwrap();
        std::fs::write(data_dir.join("USER.md"), &big_user).unwrap();
        std::fs::write(data_dir.join("orders.firm.md"), &big_firm).unwrap();
        std::fs::write(data_dir.join("ORDERS.md"), &big_orders).unwrap();
        std::fs::write(data_dir.join("MEMORY.md"), &big_memory).unwrap();
        std::fs::write(repo_dir.join("AGENTS.md"), &big_rules).unwrap();

        let cfg = ModestyConfig {
            data_dir: data_dir.to_string_lossy().to_string(),
            cwd: repo_dir.to_string_lossy().to_string(),
            ..Default::default()
        };
        let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
        let tir = ModelProfile::from_model_and_tir_mode("qwen4-35b-a3b", "kernel_merge");

        // 1. Standard mode caps oversized sections while keeping Extended Tools & Memory.
        let std_prompt = rt
            .compose_system_prompt_for_scope_and_profile(None, &tir)
            .await;
        assert!(std_prompt.contains("## Extended Tools & Memory"));
        assert!(std_prompt.contains("[... truncated; full text at ~/.modesty/SOUL.md ...]"));
        assert!(std_prompt.contains("[... truncated; full text at ~/.modesty/USER.md ...]"));
        assert!(std_prompt.contains("[... truncated; full text at ~/.modesty/ORDERS.md ...]"));
        assert!(std_prompt.contains("[... truncated; full text at ~/.modesty/MEMORY.md ...]"));
        assert!(
            std_prompt.contains("[... truncated; full text at ")
                && std_prompt.contains("AGENTS.md")
        );
        assert!(!std_prompt.contains("call read_file"));
        assert!(std_prompt.contains("`describe_tool`"));
        assert!(!std_prompt.contains("`self_rebuild`"));
        assert!(!std_prompt.contains("`subagent`"));
        // Firm orders cap at 8192 in Standard so 5KB fits cleanly.
        assert!(std_prompt.contains(&big_firm));

        // 2. Lean mode uses terse lead, tighter caps, lazy pointers, and omits Extended Tools.
        rt.set_harness_mode(HarnessMode::Lean).await;
        let lean_prompt = rt
            .compose_system_prompt_for_scope_and_profile(None, &tir)
            .await;
        assert!(lean_prompt.len() < std_prompt.len());
        assert!(!lean_prompt.contains("## Extended Tools & Memory"));
        assert!(!lean_prompt.contains("RSI Learned Routing"));
        assert!(lean_prompt.contains("`describe_tool`"));
        assert!(!lean_prompt.contains("`self_rebuild`"));
        assert!(
            lean_local_system_lead_for_tools(&tir, &["self_rebuild"]).contains("`self_rebuild`")
        );
        assert!(lean_prompt.contains("`file_attach`"));
        assert!(lean_prompt.contains("General Orders active at ~/.modesty/ORDERS.md"));
        assert!(!lean_prompt.contains(&"O".repeat(200)));
        assert!(
            lean_prompt.contains("~/.modesty/MEMORY.md")
                && lean_prompt.contains("hindsight_recall")
        );
        assert!(!lean_prompt.contains(&"M".repeat(200)));
        assert!(lean_prompt.contains("[... truncated; full text at ~/.modesty/orders.firm.md ...]"));
        assert!(!lean_prompt.contains("call read_file"));

        // 2b. AGENTS.md up to 4,600 bytes is preserved untruncated in lean_cold_start (Lean & Minimal).
        let medium_rules = format!("# Repo Rules\n{}", "G".repeat(4200));
        std::fs::write(repo_dir.join("AGENTS.md"), &medium_rules).unwrap();
        let lean_medium_rules = rt
            .compose_system_prompt_for_scope_and_profile(None, &tir)
            .await;
        assert!(lean_medium_rules.contains(&medium_rules));
        assert!(!lean_medium_rules.contains(&format!(
            "full text at {}",
            repo_dir.join("AGENTS.md").display()
        )));
        std::fs::write(repo_dir.join("AGENTS.md"), &big_rules).unwrap();

        // 3. Mid-session mode switch (Standard -> Lean) updates FrozenSessionPrompt instead of
        //    returning a stale Standard prompt, and Lean MEMORY.md SafeAppend still works!
        let sid = rt.create_session().await;
        rt.set_harness_mode(HarnessMode::Standard).await;
        let (p_std, d1) = rt
            .session_system_prompt_and_memory_delta_for_profile(&sid, None, &tir)
            .await;
        assert!(d1.is_none());
        assert!(p_std.contains("## Extended Tools & Memory"));

        rt.set_harness_mode(HarnessMode::Lean).await;
        let (p_lean, d2) = rt
            .session_system_prompt_and_memory_delta_for_profile(&sid, None, &tir)
            .await;
        assert!(d2.is_none());
        assert!(!p_lean.contains("## Extended Tools & Memory"));

        // Appending to MEMORY.md emits a SafeAppend delta while keeping Lean message 0 frozen.
        let appended_mem = format!("{big_memory}\n- New mid-session fact");
        std::fs::write(data_dir.join("MEMORY.md"), &appended_mem).unwrap();
        let (p_lean2, d3) = rt
            .session_system_prompt_and_memory_delta_for_profile(&sid, None, &tir)
            .await;
        assert_eq!(p_lean2, p_lean);
        assert!(d3
            .as_deref()
            .is_some_and(|s| s.contains("New mid-session fact")));

        // 4. Small ORDERS.md and MEMORY.md (<= 512 B) stay inline in Lean mode.
        std::fs::write(data_dir.join("ORDERS.md"), "1. Short order.").unwrap();
        std::fs::write(data_dir.join("MEMORY.md"), "- Short memory.").unwrap();
        let lean_small = rt
            .compose_system_prompt_for_scope_and_profile(None, &tir)
            .await;
        assert!(lean_small.contains("1. Short order."));
        assert!(lean_small.contains("- Short memory."));
    }

    #[tokio::test]
    async fn frozen_tool_flags_and_reset_prefix_pins_behave_deterministically() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = ModestyConfig {
            data_dir: tmp.path().join("data").to_string_lossy().to_string(),
            cwd: tmp.path().to_string_lossy().to_string(),
            ..Default::default()
        };
        let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
        let tir = ModelProfile::from_model_and_tir_mode("qwen4-35b-a3b", "kernel_merge");

        // Order 1: session_frozen_tool_flags called BEFORE session_system_prompt_and_memory_delta.
        let sid1 = rt.create_session().await;
        assert_eq!(
            rt.session_frozen_tool_flags(&sid1, false, true, false)
                .await,
            (false, true, false)
        );
        let _ = rt
            .session_system_prompt_and_memory_delta_for_profile(&sid1, None, &tir)
            .await;
        // Subsequent turns stay frozen even if live state flips.
        assert_eq!(
            rt.session_frozen_tool_flags(&sid1, true, false, true).await,
            (false, true, false)
        );

        // Explicit session invalidation allows re-latching on the next turn.
        rt.invalidate_session_prompt_cache(&sid1);
        assert_eq!(
            rt.session_frozen_tool_flags(&sid1, true, false, true).await,
            (true, false, true)
        );

        // Order 2: session_system_prompt_and_memory_delta called BEFORE session_frozen_tool_flags.
        let sid2 = rt.create_session().await;
        let _ = rt
            .session_system_prompt_and_memory_delta_for_profile(&sid2, None, &tir)
            .await;
        assert_eq!(
            rt.session_frozen_tool_flags(&sid2, true, false, false)
                .await,
            (true, false, false)
        );
        assert_eq!(
            rt.session_frozen_tool_flags(&sid2, false, true, true).await,
            (true, false, false)
        );

        // Test reset_session_prefix_pins suppressing unchanged baked note on Turn T+1.
        let p1 = rt.resolve_pinned_tail_notes(&sid2, 3, 2, Some("goal v1".into()));
        assert_eq!(p1, vec![(2, "goal v1".to_string())]);
        let _ = rt.resolve_pinned_user_stamps(&sid2, 3, 2, Some("<turn-clock>".into()));

        rt.reset_session_prefix_pins(&sid2, Some("goal v1".into()));
        // Unchanged note is suppressed (empty pins, no duplicate re-injection).
        let p_after_compact = rt.resolve_pinned_tail_notes(&sid2, 5, 4, Some("goal v1".into()));
        assert!(p_after_compact.is_empty());

        // Changed note is appended cleanly at the new index.
        let p_changed = rt.resolve_pinned_tail_notes(&sid2, 7, 6, Some("goal v2".into()));
        assert_eq!(p_changed, vec![(6, "goal v2".to_string())]);

        // invalidate_all_session_prompt_caches clears both sessions.
        rt.invalidate_all_session_prompt_caches();
        assert_eq!(
            rt.session_frozen_tool_flags(&sid2, false, false, false)
                .await,
            (false, false, false)
        );
    }

    #[tokio::test]
    async fn clear_tool_flags_preserves_kv_pins_and_dedupes_transient_tail_notes() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = ModestyConfig {
            data_dir: tmp.path().join("data").to_string_lossy().to_string(),
            cwd: tmp.path().to_string_lossy().to_string(),
            ..Default::default()
        };
        let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
        let tir = ModelProfile::from_model_and_tir_mode("glimmer-1.5-abliterated", "off");
        let sid = rt.create_session().await;
        let _ = rt
            .session_system_prompt_and_memory_delta_for_profile(&sid, None, &tir)
            .await;
        assert_eq!(
            rt.session_frozen_tool_flags(&sid, false, false, false)
                .await,
            (false, false, false)
        );
        let goal_v1 = "[Session Context Update — injected at tail to preserve prefix KV cache]\n\n## Active Goal\nShip harness fixes\n\nThis is the user's standing goal.";
        let p1 = rt.resolve_pinned_tail_notes(&sid, 3, 2, Some(goal_v1.to_string()));
        assert_eq!(p1.len(), 1);
        let stamps = rt.resolve_pinned_user_stamps(&sid, 3, 2, Some("<turn-clock>".into()));
        assert_eq!(stamps.len(), 1);

        // Clearing tool flags (used by /plan and /goal) refreshes tools WITHOUT wiping pins.
        rt.clear_session_tool_flags(&sid);
        assert_eq!(
            rt.session_frozen_tool_flags(&sid, true, true, false).await,
            (true, true, false)
        );
        let stamps_after = rt.resolve_pinned_user_stamps(&sid, 5, 4, None);
        assert_eq!(stamps_after, vec![(2, "<turn-clock>".to_string())]);

        // Turn 2: Goal unchanged + transient MEMORY.md delta -> emits ONLY the delta.
        let with_delta = format!("{goal_v1}\n\n[MEMORY.md updated mid-session]\n- Fact 1");
        let p2 = rt.resolve_pinned_tail_notes(&sid, 5, 4, Some(with_delta));
        assert_eq!(p2.len(), 2);
        assert!(!p2[1].1.contains("## Active Goal"));
        assert!(p2[1].1.contains("[MEMORY.md updated mid-session]"));

        // Turn 3: Transient delta disappears, Goal still unchanged -> zero new pins!
        let p3 = rt.resolve_pinned_tail_notes(&sid, 7, 6, Some(goal_v1.to_string()));
        assert_eq!(p3.len(), 2);

        // Turn 4: Goal actually changes -> new Goal emitted.
        let goal_v2 = "[Session Context Update — injected at tail to preserve prefix KV cache]\n\n## Active Goal\nShip harness fixes v2";
        let p4 = rt.resolve_pinned_tail_notes(&sid, 9, 8, Some(goal_v2.to_string()));
        assert_eq!(p4.len(), 3);
        assert!(p4[2].1.contains("Ship harness fixes v2"));
    }

    #[tokio::test]
    async fn pinned_guardrails_injection_respects_budget_local_only_and_prompt_spec() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();

        let cfg = ModestyConfig {
            data_dir: data_dir.to_string_lossy().to_string(),
            cwd: tmp.path().to_string_lossy().to_string(),
            model: "glimmer-1.5-abliterated".to_string(),
            harness_mode: HarnessMode::Minimal,
            ..Default::default()
        };
        let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();

        // Missing file -> None
        assert!(rt.load_pinned_guardrails_block().is_none());

        // Malformed file -> None
        std::fs::write(data_dir.join(PINNED_GUARDRAILS_FILE), "{not valid json").unwrap();
        assert!(rt.load_pinned_guardrails_block().is_none());

        // Active rules sorted by (last_eval_delta desc, promoted_at desc) & packed <= 300 tokens / 1200 bytes.
        let huge_rule = format!("- **Oversized**: {}", "word ".repeat(350));
        let doc = serde_json::json!({
            "version": 1,
            "max_tokens": 300,
            "rules": [
                {
                    "id": "rule_low",
                    "text": "- **Read Before Edit**: Always read_file before edit_file.",
                    "status": "active",
                    "promoted_at": "2026-12-21T10:00:00Z",
                    "last_eval_delta": 0.05
                },
                {
                    "id": "rule_rolled_back",
                    "text": "- **Rolled Back Rule**: Should never appear.",
                    "status": "rolled_back",
                    "promoted_at": "2026-12-21T12:00:00Z",
                    "last_eval_delta": 0.99
                },
                {
                    "id": "rule_high",
                    "text": "- **TIR Routing**: Prefer native fs_inspect and read_file over chained terminal.",
                    "status": "active",
                    "promoted_at": "2026-12-21T11:00:00Z",
                    "last_eval_delta": 0.25
                },
                {
                    "id": "rule_huge",
                    "text": huge_rule,
                    "status": "active",
                    "promoted_at": "2026-12-21T12:00:00Z",
                    "last_eval_delta": 0.50
                }
            ]
        });
        std::fs::write(
            data_dir.join(PINNED_GUARDRAILS_FILE),
            serde_json::to_string_pretty(&doc).unwrap(),
        )
        .unwrap();

        let block = rt.load_pinned_guardrails_block().unwrap();
        assert!(block.starts_with(PINNED_GUARDRAILS_HEADER));
        assert!(block.len() <= PINNED_GUARDRAILS_MAX_BYTES);
        assert!(estimate_pinned_tokens(&block) <= PINNED_GUARDRAILS_MAX_TOKENS);
        assert!(!block.contains("Rolled Back Rule"));
        assert!(!block.contains("Oversized"));
        let hi_pos = block.find("TIR Routing").unwrap();
        let lo_pos = block.find("Read Before Edit").unwrap();
        assert!(hi_pos < lo_pos, "higher last_eval_delta must sort first");

        // Local Glimmer in Minimal, Standard, Lean, Auto receives pinned guardrails.
        let glimmer =
            ModelProfile::from_model_and_tir_mode("glimmer-1.5-abliterated", "kernel_merge");
        for mode in [
            HarnessMode::Standard,
            HarnessMode::Lean,
            HarnessMode::Minimal,
            HarnessMode::Auto,
        ] {
            let p = rt
                .compose_system_prompt_with_options(None, &glimmer, None, Some(mode), true)
                .await;
            assert!(
                p.contains(PINNED_GUARDRAILS_HEADER),
                "local Glimmer must include pinned guardrails in {mode:?}"
            );
            let p_without = rt
                .compose_system_prompt_with_options(None, &glimmer, None, Some(mode), false)
                .await;
            assert!(!p_without.contains(PINNED_GUARDRAILS_HEADER));
        }

        // Cloud models (both frontier & non-frontier) NEVER receive pinned guardrails.
        for cloud_id in [
            "nous/anthropic/claude-sonnet-4.6",
            "openrouter/deepseek/deepseek-chat",
        ] {
            let cp = ModelProfile::from_model_and_tir_mode(cloud_id, "off");
            let prompt = rt
                .compose_system_prompt_with_options(
                    None,
                    &cp,
                    None,
                    Some(HarnessMode::Standard),
                    true,
                )
                .await;
            assert!(
                !prompt.contains(PINNED_GUARDRAILS_HEADER),
                "cloud model {cloud_id} must never receive pinned guardrails"
            );
        }

        // Session head stays pinned across turns when unchanged, and rebuilds when pinned_guardrails.json changes.
        let sid = rt.create_session().await;
        let (h1, _) = rt
            .session_system_prompt_and_memory_delta_for_profile(&sid, None, &glimmer)
            .await;
        assert!(h1.contains("TIR Routing"));
        let (h2, _) = rt
            .session_system_prompt_and_memory_delta_for_profile(&sid, None, &glimmer)
            .await;
        assert_eq!(h1, h2);

        let updated_doc = serde_json::json!({
            "version": 1,
            "rules": [{
                "id": "rule_v2",
                "text": "- **Updated Rule**: Fresh verified rule.",
                "status": "active",
                "promoted_at": "2026-12-21T13:00:00Z",
                "last_eval_delta": 0.40
            }]
        });
        std::fs::write(
            data_dir.join(PINNED_GUARDRAILS_FILE),
            serde_json::to_string_pretty(&updated_doc).unwrap(),
        )
        .unwrap();
        let (h3, _) = rt
            .session_system_prompt_and_memory_delta_for_profile(&sid, None, &glimmer)
            .await;
        assert_ne!(h3, h1);
        assert!(h3.contains("Updated Rule"));

        // rsi_prompt_spec is strictly read-only (does not mutate live_model or live_harness_mode).
        let spec = rt
            .rsi_prompt_spec(Some("qwen4-35b-a3b"), Some(HarnessMode::Standard), false)
            .await;
        assert_eq!(spec.model, "qwen4-35b-a3b");
        assert_eq!(spec.harness_mode, HarnessMode::Standard);
        assert!(!spec.is_cloud);
        assert!(spec.pinned_guardrails_block.is_none());
        assert_eq!(spec.system_prompt, spec.base_system_prompt);
        assert!(!spec.system_prompt.contains(PINNED_GUARDRAILS_HEADER));
        assert!(!spec.tools.is_empty());
        assert_eq!(rt.active_model().await, "glimmer-1.5-abliterated");
        assert_eq!(rt.active_harness_mode().await, HarnessMode::Minimal);

        let spec_with = rt.rsi_prompt_spec(None, None, true).await;
        assert!(spec_with.pinned_guardrails_block.is_some());
        assert!(spec_with.system_prompt.contains("Updated Rule"));
        assert!(!spec_with.base_system_prompt.contains("Updated Rule"));
    }

    #[tokio::test]
    async fn prompt_to_tool_alignment_across_modes_and_profiles() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::write(data_dir.join("MEMORY.md"), "M".repeat(1200)).unwrap();

        let cfg = ModestyConfig {
            data_dir: data_dir.to_string_lossy().to_string(),
            cwd: tmp.path().to_string_lossy().to_string(),
            hindsight_url: "http://127.0.0.1:8888".to_string(),
            ..Default::default()
        };
        let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
        let cfg_non_tir = ModestyConfig {
            data_dir: data_dir.to_string_lossy().to_string(),
            cwd: tmp.path().to_string_lossy().to_string(),
            hindsight_url: "http://127.0.0.1:8888".to_string(),
            tir_mode: "off".to_string(),
            ..Default::default()
        };
        let rt_non_tir = ModestyRuntime::init(cfg_non_tir, SecretVault::in_memory()).unwrap();

        let tir = ModelProfile::from_model_and_tir_mode("glimmer-1.5-abliterated", "kernel_merge");
        let non_tir_local = ModelProfile::from_model_and_tir_mode("glimmer-1.5-abliterated", "off");
        let frontier =
            ModelProfile::from_model_and_tir_mode("nous/anthropic/claude-sonnet-4.6", "off");

        let deferred_tools = [
            "subagent",
            "bg_task",
            "job",
            "self_rebuild",
            "tailscale_site",
            "hindsight_retain",
            "hindsight_reflect",
            "session_stats",
            "body_state",
            "apply_verified_diff",
        ];
        let situational_tools = ["plan_set", "plan_step", "goal_update", "loop_track"];
        let tir_tools = [
            "fs_inspect",
            "python_calc",
            "sandbox_shell",
            "sandbox_test",
            "sandbox_diff",
            "kb_recall",
        ];

        for (rt_ref, profile) in [(&rt, &tir), (&rt_non_tir, &non_tir_local), (&rt, &frontier)] {
            for mode in [
                HarnessMode::Standard,
                HarnessMode::Lean,
                HarnessMode::Minimal,
            ] {
                let spec = rt_ref
                    .rsi_prompt_spec(Some(&profile.raw_model), Some(mode), false)
                    .await;
                let tool_names: Vec<&str> = spec
                    .tools
                    .iter()
                    .filter_map(|s| s.pointer("/function/name").and_then(|v| v.as_str()))
                    .collect();

                for deferred in deferred_tools {
                    if !tool_names.contains(&deferred) {
                        assert!(
                            !spec.system_prompt.contains(deferred),
                            "mode={mode:?} model={} prompt names unadvertised deferred tool {deferred}:\n{}",
                            profile.raw_model,
                            spec.system_prompt
                        );
                    }
                }
                for sit in situational_tools {
                    if !tool_names.contains(&sit) {
                        assert!(
                            !spec.system_prompt.contains(sit),
                            "mode={mode:?} model={} prompt names unadvertised situational tool {sit}:\n{}",
                            profile.raw_model,
                            spec.system_prompt
                        );
                    }
                }
                if !tool_names.contains(&"mcp_plugin")
                    && !tool_names.iter().any(|t| t.starts_with("mcp__"))
                {
                    assert!(
                        !spec.system_prompt.contains("mcp_plugin"),
                        "mode={mode:?} model={} prompt names mcp_plugin with no MCP tools",
                        profile.raw_model
                    );
                }
                if !tool_names.contains(&"read_file") {
                    assert!(
                        !spec.system_prompt.contains("read_file"),
                        "mode={mode:?} model={} prompt names read_file when absent from tools",
                        profile.raw_model
                    );
                }
                if !profile.is_tir {
                    assert!(
                        !spec.system_prompt.contains("earlier work"),
                        "non-TIR mode={mode:?} model={} carries the TIR recall-first rule",
                        profile.raw_model
                    );
                    for tir_tool in tir_tools {
                        assert!(
                            !spec.system_prompt.contains(tir_tool),
                            "non-TIR mode={mode:?} model={} prompt names TIR tool {tir_tool}",
                            profile.raw_model
                        );
                    }
                } else {
                    assert!(
                        tool_names.contains(&"sys_probe"),
                        "TIR mode={mode:?} must advertise sys_probe"
                    );
                    // Recall-first rule: exactly one form of it per TIR prompt, never both.
                    let full = spec.system_prompt.matches(TIR_RECALL_FIRST_RULE).count();
                    let lean = spec
                        .system_prompt
                        .matches(tool_adapt::TIR_RECALL_FIRST_RULE_LEAN)
                        .count();
                    match mode {
                        HarnessMode::Standard => assert_eq!(
                            (full, lean),
                            (1, 0),
                            "TIR standard prompt must carry the full recall-first rule once"
                        ),
                        HarnessMode::Lean => assert_eq!(
                            (full, lean),
                            (0, 1),
                            "TIR lean prompt must carry the one-line recall-first rule once"
                        ),
                        // Minimal uses the short frontier lead, which carries the one-line rule.
                        _ => assert_eq!(
                            (full, lean),
                            (0, 1),
                            "TIR mode={mode:?} must carry the one-line recall-first rule once"
                        ),
                    }
                }
                assert!(!spec.system_prompt.contains("call read_file"));
                assert_eq!(
                    spec.system_prompt.matches("describe_tool").count(),
                    1,
                    "mode={mode:?} model={} should mention describe_tool exactly once",
                    profile.raw_model
                );
            }
        }

        // KV-pin invariant: clear_session_tool_flags / latching situational flags must NOT change message 0.
        let sid = rt.create_session().await;
        rt.set_harness_mode(HarnessMode::Minimal).await;
        let (head1, _) = rt
            .session_system_prompt_and_memory_delta_for_profile(&sid, None, &frontier)
            .await;
        let _ = rt
            .session_frozen_tool_flags(&sid, false, false, false)
            .await;
        rt.clear_session_tool_flags(&sid);
        let _ = rt.session_frozen_tool_flags(&sid, true, true, true).await;
        let (head2, _) = rt
            .session_system_prompt_and_memory_delta_for_profile(&sid, None, &frontier)
            .await;
        assert_eq!(
            head1, head2,
            "message 0 must stay invariant across tool flag transitions"
        );

        // Regression 1: `--persona coder` in Standard non-TIR mode must NOT leak TIR tools.
        let coder_prompt = persona_by_name("coder")
            .expect("coder persona exists")
            .system_prompt;
        let composed_coder = rt
            .compose_system_prompt_with_options(
                None,
                &frontier,
                Some(coder_prompt),
                Some(HarnessMode::Standard),
                false,
            )
            .await;
        assert!(composed_coder.contains("## Method"));
        assert!(composed_coder.contains("## Reporting"));
        for leaked in ["fs_inspect", "sandbox_shell", "sandbox_test", "in-GPU"] {
            assert!(
                !composed_coder.contains(leaked),
                "Standard non-TIR coder prompt leaked {leaked}:\n{composed_coder}"
            );
        }

        // Regression 2: custom config system_prompt mentioning uncallable mcp__* or self_rebuild
        // must strip uncallable tool references in Standard mode (both TIR and non-TIR).
        let custom_sys = "You are Modesty running on local Barbatos. Use `mcp__fleet__fleet_health` for fleet checks and `mcp__browser__browser_open` for web pages. SELF-MODIFICATION: Edit ~/modesty and run `self_rebuild`.";
        for prof in [&tir, &frontier] {
            let composed_custom = rt
                .compose_system_prompt_with_options(
                    None,
                    prof,
                    Some(custom_sys),
                    Some(HarnessMode::Standard),
                    false,
                )
                .await;
            assert!(composed_custom.contains("SELF-MODIFICATION: Edit ~/modesty."));
            for forbidden in [
                "mcp__fleet__fleet_health",
                "mcp__browser__browser_open",
                "self_rebuild",
            ] {
                assert!(
                    !composed_custom.contains(forbidden),
                    "Standard custom prompt for {} leaked {forbidden}:\n{composed_custom}",
                    prof.raw_model
                );
            }
        }
    }
}
