use std::path::{Path, PathBuf};

use anyhow::Result;

use crate::checkpoints::MAX_COMPLETED_RECORDS;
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

use super::{FrozenSessionPrompt, ModestyRuntime};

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
        if content.len() > 32 * 1024 {
            anyhow::bail!("memory file exceeds 32KB limit");
        }
        let dir = self.data_dir_path();
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(filename);
        std::fs::write(&path, content)?;
        Ok(path)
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

    pub async fn compose_system_prompt_for_scope_and_profile_with_base(
        &self,
        scope: Option<&ScopeDefinition>,
        profile: &ModelProfile,
        base_override: Option<&str>,
    ) -> String {
        let raw_base = match base_override.map(str::trim).filter(|s| !s.is_empty()) {
            Some(ov) => ov.to_string(),
            None => self.live_system_prompt.read().await.clone(),
        };
        let minimal_mode = self.is_minimal_harness_for(profile).await;
        let base = if minimal_mode && base_override.map(str::trim).unwrap_or("").is_empty() {
            tool_adapt::minimal_frontier_system_lead(profile)
        } else {
            tool_adapt::adapt_system_prompt_for_profile(&raw_base, profile)
        };
        let mut sections = vec![base];
        let soul = self.read_memory_file("SOUL.md");
        if !soul.trim().is_empty() {
            let soul_body = if minimal_mode {
                strip_local_routing_guardrails(soul.trim())
            } else {
                soul.trim().to_string()
            };
            if !soul_body.is_empty() {
                sections.push(format!(
                    "## Soul & Voice (`~/.modesty/SOUL.md`)\n{soul_body}"
                ));
            }
        }
        let user = self.read_memory_file("USER.md");
        if !user.trim().is_empty() {
            sections.push(format!(
                "## User Profile (`~/.modesty/USER.md`)\n{}",
                user.trim()
            ));
        }
        let data_dir = self.data_dir_path();
        let firm_orders_md = read_orders_md_capped(&firm_orders_md_path(&data_dir));
        if !firm_orders_md.is_empty() {
            sections.push(format!(
                "## Firm General Orders (`orders.firm.md` — immutable)\n{}",
                firm_orders_md
            ));
        }
        let owner_orders_md = read_orders_md_capped(&orders_md_path(&data_dir));
        if !owner_orders_md.is_empty() {
            sections.push(format!(
                "## General Orders (`~/.modesty/ORDERS.md`)\n{}",
                owner_orders_md
            ));
        }
        let memory = self.read_memory_file("MEMORY.md");
        let memory_clean = strip_generated_prompt_sections(memory.trim());
        if !memory_clean.is_empty() {
            sections.push(format!(
                "## Persistent Memory (`~/.modesty/MEMORY.md`)\n{memory_clean}"
            ));
        }
        // Module 4: Deterministic per-repo rules (MODESTY.md / AGENTS.md / .modesty/rules.md, capped at 16 KB)
        if let Some((rule_path, rules)) = load_repo_rules(Path::new(&self.config.cwd)) {
            let rule_label = rule_path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "MODESTY.md".to_string());
            sections.push(format!("## Repository Rules (`{rule_label}`)\n{rules}"));
        }
        // Module 4: Deterministic sorted 1-line skill catalog (full body loaded on demand via load_skill)
        let skill_reg = SkillRegistry::scan(&self.data_dir_path(), Path::new(&self.config.cwd));
        if !skill_reg.is_empty() {
            sections.push(format!(
                "## Available Skills (call `load_skill` to read full instructions)\n{}",
                skill_reg.render_catalog()
            ));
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
        if !deferred_catalog.is_empty() {
            sections.push(format!(
                "## Available MCP Plugins (deferred — call `mcp_plugin(action=\"describe\", plugin=\"...\")` for tool schemas, then `mcp_plugin(action=\"call\", plugin=\"...\", tool=\"...\", arguments={{...}})`)\n{}",
                deferred_catalog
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
        if !minimal_mode {
            let proprio_enabled = self.senses.proprio_config().enabled;
            // MOD-262: hide extended tools whose extension domain is disabled.
            let ext_list: Vec<&str> = Self::EXTENDED_BUILTIN_TOOL_NAMES
                .iter()
                .copied()
                .filter(|n| {
                    (proprio_enabled || *n != "body_state")
                        && self.extended_tool_enabled_for_controls(n)
                })
                .collect();
            let memory_line = if self.hindsight.base_url.is_empty() {
                "- Hindsight long-term memory is not configured on this workstation (set `hindsight_url` to enable).".to_string()
            } else {
                format!("- Hindsight long-term memory is active on `{}` (bank `{}`): use `hindsight_recall` to retrieve past facts and `memory_update` / `hindsight_retain` to save durable facts.", self.hindsight.base_url, hs_bank)
            };
            sections.push(format!(
                "## Extended Tools & Memory\n\
                 {}\n\
                 - Extended built-in tools (call `describe_tool` for exact parameters, or invoke directly): {}.\n\
                 - Use `subagent` for parallel specialist subtasks, `bg_task`/`job` for long-running processes{}.",
                memory_line,
                ext_list.join(", "),
                if self.config.extension_controls.sites_enabled { ", and `tailscale_site` (tailnet-only unless Funnel is requested) to host or proxy local web apps" } else { "" }
            ));
        }
        sections.join("\n\n")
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
        let mode_key = if minimal_mode {
            format!("{}:minimal", profile.prompt_cache_key())
        } else {
            profile.prompt_cache_key()
        };
        let seq = self
            .session_prompt_seq
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);

        let cur_mem = self.read_memory_file("MEMORY.md");
        let cur_user = self.read_memory_file("USER.md");
        let cur_soul = self.read_memory_file("SOUL.md");

        let cached_outcome = {
            let mut map = self
                .session_prompt_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = map.get_mut(session_id) {
                if entry.scope_name == scope_name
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
            .compose_system_prompt_for_scope_and_profile_with_base(
                scope,
                profile,
                session_persona_prompt.as_deref(),
            )
            .await;
        {
            let mut map = self
                .session_prompt_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            map.insert(
                session_id.to_string(),
                FrozenSessionPrompt {
                    system_prompt: sys_prompt.clone(),
                    last_seen_memory_md: cur_mem,
                    user_md_snapshot: cur_user,
                    soul_md_snapshot: cur_soul,
                    scope_name,
                    base_prompt,
                    model_mode_key: mode_key,
                    last_used_seq: seq,
                    injected_tail_notes: Vec::new(),
                    pinned_user_stamps: Vec::new(),
                },
            );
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
        (sys_prompt, None)
    }

    /// Pin any *new* dynamic tail context note at `insert_idx` in `session_prompt_cache`
    /// and return all pinned `(history_idx, content)` notes for this session in order.
    ///
    /// Why: injecting an ephemeral note before the current user turn and dropping it on the
    /// next turn shifts every subsequent token and invalidates Barbatos's recurrent `conv_snap`
    /// prefix cache. Pinning previously injected notes at their original history index and
    /// suppressing duplicate unchanged notes keeps the prompt strictly append-only across turns.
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
        // If history was rewound/truncated (e.g. undo checkpoint), discard out-of-range pins.
        entry
            .injected_tail_notes
            .retain(|(idx, _)| *idx <= history_len);
        if let Some(note) = candidate_note {
            let unchanged = entry
                .injected_tail_notes
                .last()
                .is_some_and(|(_, prev)| prev == &note);
            if !unchanged {
                entry.injected_tail_notes.push((insert_idx, note));
            }
        }
        entry.injected_tail_notes.clone()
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
        self.build_dynamic_tail_context_with_loops(session_id, memory_delta, is_tir_model, &[])
    }

    pub(crate) fn build_dynamic_tail_context_with_loops(
        &self,
        session_id: &str,
        memory_delta: Option<&str>,
        is_tir_model: bool,
        open_loops: &[crate::store::OpenLoop],
    ) -> Option<String> {
        let mut sections: Vec<String> = Vec::new();
        // Owner name for the goal/plan surfaces below: read from USER.md,
        // never hardcoded — a gateway provisioned for someone else is not
        // the first owner's, and its prompt must not say so.
        let owner = self.owner_first_name();
        let owner_subject = owner.as_deref().unwrap_or("The user");
        let owner_object = owner.as_deref().unwrap_or("the user");
        if let Some(g) = self.load_goal() {
            if g.status == "active" {
                let mut note = format!(
                    "## Active Goal\n{}\n\nThis is {}'s standing goal. Advance it whenever the work naturally connects, and log meaningful progress with the goal_update tool (brief notes). Only {} closes a goal; never mark it done yourself.",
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
