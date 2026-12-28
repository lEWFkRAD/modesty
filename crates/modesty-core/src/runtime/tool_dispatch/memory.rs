//! Fast-dispatch memory, session, plan, goal, and loop tool handlers.

use std::collections::BTreeMap;
use std::time::Duration;

use chrono::Utc;
use serde_json::{json, Value};
use tokio::sync::mpsc::UnboundedSender;

use modesty_effects::EffectOutcome;
use modesty_rsi::{TirHopRecord, TurnTrace};

use crate::builtin_tools::BuiltinTool;
use crate::events::{GoalLogEntry, PlanState, PlanStep, StreamEvent};
use crate::llm::ToolCall;
use crate::runtime::ActiveTurnTelemetry;
use crate::scopes::ScopeDefinition;
use crate::tools_builtin::BuiltinToolExecutor;

use super::super::{plan_steps_to_todos, ModestyRuntime};
use super::helpers::{
    arg_action_or, arg_bool, arg_clean, arg_clean_string, arg_i64, arg_lower, arg_lower_or,
    arg_opt_string, arg_str, arg_str_or, arg_str_vec, arg_trimmed, arg_u64, arg_u64_or, err_out,
    json_ok, map_result, map_result_prefixed, ok_out, pretty_json, status_out,
};

impl ModestyRuntime {
    pub(crate) async fn try_execute_memory_tool(
        &self,
        session_id: &str,
        tc: &ToolCall,
        scope: Option<&ScopeDefinition>,
        tx: &UnboundedSender<StreamEvent>,
    ) -> Option<EffectOutcome> {
        let tool = BuiltinTool::from_name(&tc.name)?;
        if !tool.meta().fast_memory_dispatch {
            return None;
        }
        let args: Value = serde_json::from_str(&tc.arguments).unwrap_or_else(|_| json!({}));
        let path_rules = match self.path_rules(scope) {
            Ok(rules) => rules,
            Err(e) => return Some(err_out(e.to_string())),
        };
        let tctx = self.tool_exec_ctx(session_id, None, path_rules.as_deref());
        let out = match tool {
            BuiltinTool::ListDir => BuiltinToolExecutor::execute_list_dir(&tctx, &args).await,
            BuiltinTool::ReadFile => BuiltinToolExecutor::execute_read_file(&tctx, &args).await,
            BuiltinTool::ViewImage => BuiltinToolExecutor::execute_view_image(&tctx, &args).await,
            BuiltinTool::SearchFiles => {
                BuiltinToolExecutor::execute_search_files(&tctx, &args).await
            }
            BuiltinTool::SessionStats => self.memory_session_stats(session_id, &args),
            BuiltinTool::BodyState => self.memory_body_state(session_id, &args, scope).await,
            BuiltinTool::SearchSession => {
                self.memory_search_session(session_id, &args, scope).await
            }
            BuiltinTool::ReadSession => self.memory_read_session(session_id, &args, scope).await,
            BuiltinTool::OtherWork => {
                let hours = arg_u64_or(&args, "hours", 24);
                match self.other_work_report(session_id, hours, scope).await {
                    Ok(report) => ok_out(report),
                    Err(e) => err_out(e),
                }
            }
            BuiltinTool::Project => match self.project_tool(session_id, &args, scope).await {
                Ok(said) => ok_out(self.scrub(&said)),
                Err(e) => err_out(e.to_string()),
            },
            BuiltinTool::PlanSet => self.memory_plan_set(session_id, &args, tx).await,
            BuiltinTool::PlanStep => self.memory_plan_step(session_id, &args, tx).await,
            BuiltinTool::LoadSkill => BuiltinToolExecutor::execute_load_skill(&tctx, &args),
            BuiltinTool::DescribeTool => self.memory_describe_tool(&args),
            BuiltinTool::McpPlugin => {
                return BuiltinToolExecutor::execute_mcp_plugin_meta(&tctx, &args).await;
            }
            BuiltinTool::AskUser => self.memory_ask_user(session_id, &args, tx).await,
            BuiltinTool::GoalUpdate => self.memory_goal_update(session_id, &args),
            BuiltinTool::LoopTrack => self.memory_loop_track(session_id, &args, scope).await,
            BuiltinTool::MemoryUpdate => self.memory_update(&args, scope),
            BuiltinTool::HindsightRecall => {
                BuiltinToolExecutor::execute_hindsight_recall(&tctx, &args).await
            }
            BuiltinTool::HindsightRetain => {
                BuiltinToolExecutor::execute_hindsight_retain(&tctx, &args).await
            }
            BuiltinTool::HindsightReflect => {
                BuiltinToolExecutor::execute_hindsight_reflect(&tctx, &args).await
            }
            BuiltinTool::HindsightThoughts => {
                BuiltinToolExecutor::execute_hindsight_thoughts(&tctx, &args).await
            }
            BuiltinTool::ApplyVerifiedDiff
            | BuiltinTool::WriteFile
            | BuiltinTool::EditFile
            | BuiltinTool::Terminal
            | BuiltinTool::SelfRebuild
            | BuiltinTool::FileAttach
            | BuiltinTool::WebSearch
            | BuiltinTool::WebFetch
            | BuiltinTool::Subagent
            | BuiltinTool::BgTask
            | BuiltinTool::Job
            | BuiltinTool::PeerList
            | BuiltinTool::PeerMessage
            | BuiltinTool::TailscaleSite
            | BuiltinTool::Memory
            | BuiltinTool::WebSearchEx
            | BuiltinTool::SkillsList
            | BuiltinTool::SkillView
            | BuiltinTool::CtxGrep
            | BuiltinTool::CtxLines
            | BuiltinTool::CtxInfo
            | BuiltinTool::Plan
            | BuiltinTool::Todo
            | BuiltinTool::TodoList
            | BuiltinTool::ProjectNote
            | BuiltinTool::SysProbe => return None,
        };
        Some(out)
    }

    fn memory_session_stats(&self, session_id: &str, args: &Value) -> EffectOutcome {
        let req_scope = arg_str_or(args, "scope", "current");
        let explicit_sid = arg_clean(args, "session_id");
        let limit = arg_u64_or(args, "limit", 10).clamp(1, 30) as usize;
        let include_hops = arg_bool(
            args,
            "include_hops",
            req_scope != "recent" || explicit_sid.is_some(),
        );

        let traces_res = if let Some(sid) = explicit_sid {
            self.rsi.session_turns(sid, limit)
        } else if req_scope == "recent" {
            self.rsi.recent(limit)
        } else {
            self.rsi.session_turns(session_id, limit)
        };
        let traces = match traces_res {
            Ok(traces) => traces,
            Err(e) => return err_out(format!("session_stats failed: {e}")),
        };

        let mut totals = SessionStatsTotals::default();
        let newest_first = req_scope == "recent" && explicit_sid.is_none();
        let mut turn_rows = Vec::with_capacity(traces.len());
        for (idx, t) in traces.iter().enumerate() {
            totals.add_trace(t, newest_first);
            turn_rows.push(trace_stats_row(idx + 1, t, include_hops));
        }

        let target_sid = explicit_sid.unwrap_or(session_id);
        let mut live_turn_included = false;
        if req_scope != "recent" || explicit_sid.is_some() {
            if let Some(live) = self.active_turn_telemetry(target_sid) {
                live_turn_included = true;
                totals.add_live(&live);
                turn_rows.push(live_stats_row(
                    turn_rows.len() + 1,
                    target_sid,
                    &live,
                    include_hops,
                ));
            }
        }

        let payload = json!({
            "source": if live_turn_included { "rsi.db+live_in_flight" } else { "rsi.db" },
            "scope": if explicit_sid.is_some() { "session_id" } else { req_scope },
            "session_id": target_sid,
            "turn_count": turn_rows.len(),
            "live_turn_included": live_turn_included,
            "totals": totals.into_json(),
            "turns": turn_rows,
        });
        json_ok(&payload)
    }

    async fn memory_body_state(
        &self,
        session_id: &str,
        args: &Value,
        scope: Option<&ScopeDefinition>,
    ) -> EffectOutcome {
        let cfg = self.senses.proprio_config();
        if !cfg.enabled {
            return status_out(
                false,
                "disabled",
                "body_state is disabled (`proprioception.enabled = false`).",
            );
        }
        let detail = arg_lower_or(args, "detail", "summary");
        let full = detail == "full";
        let scope_name = scope.map(|s| s.name.as_str());
        let snap = self.live_body_snapshot(Some(session_id), scope_name).await;
        let ctx_tokens = self
            .sessions
            .get_messages(session_id)
            .await
            .map(|msgs| crate::history::estimate_messages_tokens(&msgs))
            .unwrap_or(0);
        let report =
            crate::senses::proprioception::render_body_state(&snap, ctx_tokens, &cfg, full);
        ok_out(report)
    }

    /// Whether a turn running in `scope` may read a chat stored under `other_scope`. Chats of one
    /// scope see each other. Across scopes, neither side may be private (`no_rsi_export`), and a
    /// scope that is no longer defined counts as private.
    pub(crate) fn other_chat_visible(
        &self,
        scope: Option<&ScopeDefinition>,
        other_scope: Option<&str>,
    ) -> bool {
        fn named(name: Option<&str>) -> Option<String> {
            name.map(|n| n.trim().to_ascii_lowercase())
                .filter(|n| !n.is_empty() && n != "default")
        }
        let here = named(scope.map(|s| s.name.as_str()));
        let there = named(other_scope);
        if here == there {
            return true;
        }
        if scope.is_some_and(|s| s.no_rsi_export) {
            return false;
        }
        match there {
            None => true,
            Some(name) => self
                .checked_scopes()
                .ok()
                .and_then(|file| file.get(&name).map(|def| !def.no_rsi_export))
                .unwrap_or(false),
        }
    }

    /// The chat a session tool call reads: the current one, or the one named by `session_id`
    /// when it exists and [`Self::other_chat_visible`] allows it.
    async fn session_tool_target(
        &self,
        tool: &str,
        session_id: &str,
        args: &Value,
        scope: Option<&ScopeDefinition>,
    ) -> Result<String, String> {
        let other = arg_trimmed(args, "session_id");
        if other.is_empty() || other == session_id {
            return Ok(session_id.to_string());
        }
        // One answer for "missing" and "not allowed", so a private chat's id cannot be probed.
        let denied = || format!("{tool}: no readable session with id `{other}`");
        if !self.sessions.session_exists(other).await.unwrap_or(false) {
            return Err(denied());
        }
        let other_scope = self
            .sessions
            .get_session_scope(other)
            .await
            .map_err(|_| denied())?;
        if !self.other_chat_visible(scope, other_scope.as_deref()) {
            return Err(denied());
        }
        Ok(other.to_string())
    }

    /// `search_session` with `all_sessions`: which chats mention the query, newest first.
    async fn memory_search_all_sessions(
        &self,
        session_id: &str,
        query: &str,
        limit: usize,
        scope: Option<&ScopeDefinition>,
    ) -> EffectOutcome {
        // The index takes FTS5 syntax. Words with punctuation (paths, `a:b`) are not valid
        // syntax, so those are searched again as one quoted phrase.
        let found = match self.sessions.search(query).await {
            Ok(found) => Ok(found),
            Err(_) => {
                let phrase = format!("\"{}\"", query.replace('"', "\"\""));
                self.sessions.search(&phrase).await
            }
        };
        map_result_prefixed(found, "search_session", |found| {
            let sessions: Vec<Value> = found
                .iter()
                .filter(|s| self.other_chat_visible(scope, s.scope.as_deref()))
                .take(limit)
                .map(|s| {
                    json!({
                        "session_id": s.id,
                        "title": s.title,
                        "updated_at": s.updated_at,
                        "matching_messages": s.message_count,
                        "current": s.id == session_id,
                    })
                })
                .collect();
            let payload = json!({
                "query": query,
                "all_sessions": true,
                "session_count": sessions.len(),
                "sessions": sessions,
                "next": "search_session(query, session_id) gives turn numbers in one of these; read_session(session_id, start_turn) reads them",
            });
            self.scrub(&pretty_json(&payload))
        })
    }

    async fn memory_search_session(
        &self,
        session_id: &str,
        args: &Value,
        scope: Option<&ScopeDefinition>,
    ) -> EffectOutcome {
        let query = arg_trimmed(args, "query");
        if query.is_empty() {
            return err_out("search_session requires a non-empty `query` string");
        }
        let limit = arg_u64_or(args, "limit", 8).clamp(1, 25) as usize;
        if arg_bool(args, "all_sessions", false) {
            return self
                .memory_search_all_sessions(session_id, query, limit, scope)
                .await;
        }
        let target = match self
            .session_tool_target("search_session", session_id, args, scope)
            .await
        {
            Ok(target) => target,
            Err(e) => return err_out(e),
        };
        let session_id = target.as_str();
        let include_tool_outputs = arg_bool(args, "include_tool_outputs", false);
        let result = self
            .sessions
            .search_session_messages(session_id, query, limit, include_tool_outputs)
            .await;
        map_result_prefixed(result, "search_session", |(total_turns, hits)| {
            let payload = json!({
                "session_id": session_id,
                "query": query,
                "total_turns": total_turns,
                "hit_count": hits.len(),
                "hits": hits,
            });
            self.scrub(&pretty_json(&payload))
        })
    }

    async fn memory_read_session(
        &self,
        session_id: &str,
        args: &Value,
        scope: Option<&ScopeDefinition>,
    ) -> EffectOutcome {
        let target = match self
            .session_tool_target("read_session", session_id, args, scope)
            .await
        {
            Ok(target) => target,
            Err(e) => return err_out(e),
        };
        let session_id = target.as_str();
        let start_turn = arg_u64(args, "start_turn").map(|n| (n as usize).max(1));
        let end_turn = arg_u64(args, "end_turn").map(|n| (n as usize).max(1));
        let include_tool_outputs = arg_bool(args, "include_tool_outputs", false);
        let max_chars = arg_u64_or(args, "max_chars", 12_000).clamp(1_000, 32_000) as usize;
        let result = self
            .sessions
            .read_session_turns(
                session_id,
                start_turn,
                end_turn,
                include_tool_outputs,
                max_chars,
            )
            .await;
        map_result_prefixed(result, "read_session", |res| {
            self.scrub(&serde_json::to_string_pretty(res).unwrap_or_else(|_| "{}".to_string()))
        })
    }

    async fn memory_plan_set(
        &self,
        session_id: &str,
        args: &Value,
        tx: &UnboundedSender<StreamEvent>,
    ) -> EffectOutcome {
        let steps = parse_plan_steps(args, "steps");
        if steps.is_empty() {
            return err_out("plan_set needs a non-empty steps array of strings.");
        }
        let now = Utc::now().to_rfc3339();
        let mut plan = self.load_plan(session_id).unwrap_or(PlanState {
            task: String::new(),
            mode: "executing".to_string(),
            steps: Vec::new(),
            created_at: now.clone(),
            updated_at: now.clone(),
        });
        let count = steps.len();
        plan.steps = steps;
        plan.updated_at = now;
        match self.save_plan(session_id, &plan) {
            Ok(()) => {
                self.sync_plan_todos(session_id, &plan, tx).await;
                ok_out(format!(
                    "Plan saved ({count} steps):\n{}",
                    Self::render_plan_checklist(&plan)
                ))
            }
            Err(e) => err_out(format!("plan_set failed: {e}")),
        }
    }

    async fn memory_plan_step(
        &self,
        session_id: &str,
        args: &Value,
        tx: &UnboundedSender<StreamEvent>,
    ) -> EffectOutcome {
        let n = arg_u64_or(args, "step", 0) as usize;
        let status = arg_lower(args, "status");
        let Some(mut plan) = self.load_plan(session_id) else {
            return err_out("No plan exists in this session.");
        };
        if n < 1
            || n > plan.steps.len()
            || !["pending", "active", "done", "skipped"].contains(&status.as_str())
        {
            return err_out(format!(
                "plan_step: step must be between 1 and {} and status one of pending|active|done|skipped.",
                plan.steps.len()
            ));
        }
        plan.steps[n - 1].status = status.clone();
        plan.updated_at = Utc::now().to_rfc3339();
        if plan
            .steps
            .iter()
            .all(|s| s.status == "done" || s.status == "skipped")
        {
            plan.mode = "done".to_string();
        }
        let _ = self.save_plan(session_id, &plan);
        self.sync_plan_todos(session_id, &plan, tx).await;
        ok_out(format!(
            "Step {n} marked {status}.\n{}",
            Self::render_plan_checklist(&plan)
        ))
    }

    async fn sync_plan_todos(
        &self,
        session_id: &str,
        plan: &PlanState,
        tx: &UnboundedSender<StreamEvent>,
    ) {
        let todos = plan_steps_to_todos(&plan.steps);
        let _ = self.sessions.save_session_todos(session_id, &todos).await;
        let _ = tx.send(StreamEvent::TodoUpdated { items: todos });
    }

    fn memory_describe_tool(&self, args: &Value) -> EffectOutcome {
        let proprio_enabled = self.senses.proprio_config().enabled;
        let requested = requested_describe_names(args);
        if requested.is_empty() {
            let available: Vec<&str> = Self::EXTENDED_BUILTIN_TOOL_NAMES
                .iter()
                .copied()
                // MOD-262: hide disabled extension-domain tools from describe_tool too.
                .filter(|n| {
                    (proprio_enabled || *n != "body_state")
                        && self.extended_tool_enabled_for_controls(n)
                })
                .collect();
            let out = json!({
                "extended_tools": available,
                "hint": "Pass name or names:[...] to retrieve exact parameter schemas, or invoke any extended tool directly."
            });
            return ok_out(pretty_json(&out));
        }

        let mut found: Vec<Value> = Vec::new();
        let mut missing: Vec<String> = Vec::new();
        for req_name in &requested {
            // MOD-262: disabled extension-domain tools are unknown to describe_tool.
            if (req_name == "body_state" && !proprio_enabled)
                || !self.extended_tool_enabled_for_controls(req_name)
            {
                missing.push(req_name.clone());
                continue;
            }
            if let Some(spec) = Self::builtin_tool_specs_ref().iter().find(|s| {
                s.pointer("/function/name").and_then(|v| v.as_str()) == Some(req_name.as_str())
            }) {
                found.push(spec.clone());
            } else {
                missing.push(req_name.clone());
            }
        }
        let out = json!({
            "schemas": found,
            "unknown": missing,
        });
        let ok = !found.is_empty() || missing.is_empty();
        let status = if found.is_empty() && !missing.is_empty() {
            "error"
        } else {
            "ok"
        };
        status_out(ok, status, pretty_json(&out))
    }

    async fn memory_ask_user(
        &self,
        session_id: &str,
        args: &Value,
        tx: &UnboundedSender<StreamEvent>,
    ) -> EffectOutcome {
        let question = arg_trimmed(args, "question").to_string();
        if question.is_empty() {
            return err_out("ask_user requires a non-empty question.");
        }
        let options = arg_str_vec(args, "options").unwrap_or_default();
        let multi_select = arg_bool(args, "multi_select", false);
        self.wait_ask_user_for_session(
            Some(session_id.to_string()),
            question,
            options,
            multi_select,
            Duration::from_secs(600),
            tx,
        )
        .await
    }

    fn memory_goal_update(&self, session_id: &str, args: &Value) -> EffectOutcome {
        let note = arg_trimmed(args, "note").to_string();
        if note.is_empty() {
            return err_out("goal_update needs a non-empty note.");
        }
        match self.load_goal(session_id) {
            Some(mut g) if g.status == "active" => {
                g.log.push(GoalLogEntry {
                    ts: Utc::now().to_rfc3339(),
                    note: note.clone(),
                });
                g.updated_at = Utc::now().to_rfc3339();
                map_result_prefixed(self.save_goal(session_id, &g), "goal_update", |()| {
                    format!("Logged goal progress: {note}")
                })
            }
            _ => err_out("No active goal in this chat to log progress against."),
        }
    }

    async fn memory_loop_track(
        &self,
        session_id: &str,
        args: &Value,
        scope: Option<&ScopeDefinition>,
    ) -> EffectOutcome {
        // MOD-262: hard-deny the proactivity domain at dispatch when disabled by config.
        if !self.config.extension_controls.proactivity_enabled {
            return err_out("DENIED: proactivity extension is disabled (config [extension_controls].proactivity_enabled = false)");
        }
        let action = arg_action_or(args, "list");
        let active_scope_name = scope
            .map(|s| s.name.as_str())
            .unwrap_or("default")
            .to_string();
        let is_private_scope = scope.is_some_and(|s| s.no_rsi_export);
        match action.as_str() {
            "list" => {
                self.loop_track_list(&active_scope_name, is_private_scope)
                    .await
            }
            "add" => {
                self.loop_track_add(session_id, args, &active_scope_name)
                    .await
            }
            "resolve" | "dismiss" => self.loop_track_close(args, &action).await,
            _ => err_out("loop_track action must be add, list, resolve, or dismiss."),
        }
    }

    async fn loop_track_list(
        &self,
        active_scope_name: &str,
        is_private_scope: bool,
    ) -> EffectOutcome {
        let _ = self.sessions.expire_stale_open_loops().await;
        match self
            .sessions
            .list_open_loops_for_prompt(active_scope_name, is_private_scope, 20)
            .await
        {
            Ok(loops) if loops.is_empty() => {
                ok_out(format!("No open loops in scope '{active_scope_name}'."))
            }
            Ok(loops) => {
                let lines: Vec<String> = loops
                    .iter()
                    .map(|l| {
                        let due = l
                            .due_at
                            .as_deref()
                            .map(|d| format!(" (due {d})"))
                            .unwrap_or_default();
                        format!(
                            "- [{}] `{}` ({}, {}){}: {}",
                            l.priority, l.id, l.kind, l.scope, due, l.title
                        )
                    })
                    .collect();
                ok_out(lines.join("\n"))
            }
            Err(e) => err_out(format!("loop_track list failed: {e}")),
        }
    }

    async fn loop_track_add(
        &self,
        session_id: &str,
        args: &Value,
        active_scope_name: &str,
    ) -> EffectOutcome {
        let raw_title = arg_trimmed(args, "title");
        let raw_detail = arg_trimmed(args, "detail");
        if raw_title.is_empty() {
            return err_out("loop_track add requires a non-empty title.");
        }
        let title = self.scrub(raw_title);
        let detail = self.scrub(raw_detail);
        let kind = arg_str_or(args, "kind", "follow_up").to_string();
        let priority = arg_opt_string(args, "priority");
        let due_at = arg_clean_string(args, "due_at");
        let stale_hours = arg_i64(args, "stale_after_hours")
            .map(|h| h.clamp(1, 2160))
            .unwrap_or(336);
        let stale_after = Some((Utc::now() + chrono::Duration::hours(stale_hours)).to_rfc3339());
        let owner = self.owner_first_name();
        match self
            .sessions
            .upsert_open_loop(crate::store::NewOpenLoop {
                dedupe_key: None,
                owner,
                scope: Some(active_scope_name.to_string()),
                kind,
                title,
                detail,
                source_session_id: Some(session_id.to_string()),
                priority,
                due_at,
                stale_after,
            })
            .await
        {
            Ok((rec, created)) => ok_out(format!(
                "{} open loop `{}` in scope '{}': {}",
                if created { "Tracked" } else { "Updated" },
                rec.id,
                rec.scope,
                rec.title
            )),
            Err(e) => err_out(format!("loop_track add failed: {e}")),
        }
    }

    async fn loop_track_close(&self, args: &Value, action: &str) -> EffectOutcome {
        let id = arg_trimmed(args, "id");
        if id.is_empty() {
            return err_out(format!("loop_track {action} requires an id."));
        }
        let target_status = if action == "resolve" {
            "resolved"
        } else {
            "dismissed"
        };
        match self
            .sessions
            .update_open_loop_status(id, target_status)
            .await
        {
            Ok(Some(rec)) => ok_out(format!(
                "Open loop `{}` marked {target_status}: {}",
                rec.id, rec.title
            )),
            Ok(None) => err_out(format!("Open loop not found: {id}")),
            Err(e) => err_out(format!("loop_track {action} failed: {e}")),
        }
    }

    fn memory_update(&self, args: &Value, scope: Option<&ScopeDefinition>) -> EffectOutcome {
        if scope.is_some_and(|s| s.no_rsi_export) {
            let sname = scope.map(|s| s.name.as_str()).unwrap_or("private");
            return status_out(
                false,
                "scope_denied",
                format!(
                    "DENIED: cannot write to global MEMORY.md/USER.md/SOUL.md from private scope '{sname}' (no_rsi_export=true); use hindsight_retain or private journal storage instead."
                ),
            );
        }
        let file = arg_str_or(args, "file", "MEMORY.md");
        let mode = arg_str_or(args, "mode", "append");
        let raw_content = arg_str(args, "content");
        let clean = self.scrub(raw_content);
        let next_body = if mode == "replace" {
            clean
        } else {
            let cur = self.read_memory_file(file);
            if cur.trim().is_empty() {
                clean
            } else {
                format!("{}\n{}\n", cur.trim_end(), clean.trim())
            }
        };
        map_result(self.write_memory_file(file, &next_body), |p| {
            format!("Updated {} ({} bytes).", p.display(), next_body.len())
        })
    }
}

fn parse_plan_steps(args: &Value, key: &str) -> Vec<PlanStep> {
    args.get(key)
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|s| {
                    s.as_str().map(|t| PlanStep {
                        text: t.to_string(),
                        status: "pending".to_string(),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn requested_describe_names(args: &Value) -> Vec<String> {
    let mut requested: Vec<String> = Vec::new();
    if let Some(name) = arg_clean(args, "name") {
        requested.push(name.to_string());
    }
    if let Some(arr) = args.get("names").and_then(|v| v.as_array()) {
        for name in arr
            .iter()
            .filter_map(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if !requested.iter().any(|r| r.as_str() == name) {
                requested.push(name.to_string());
            }
        }
    }
    requested
}

fn round_1(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

fn cache_hit_pct(cached: u64, prompt: u64) -> f64 {
    if prompt > 0 {
        round_1((cached as f64 / prompt as f64) * 100.0)
    } else {
        0.0
    }
}

fn tool_counts(hops: &[TirHopRecord]) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for hop in hops {
        *counts.entry(hop.tool.clone()).or_insert(0) += 1;
    }
    counts
}

#[derive(Default)]
struct SessionStatsTotals {
    tir: usize,
    outer: u64,
    prompt: u64,
    peak_prompt: u64,
    peak_context: u64,
    latest_context: u64,
    cached: u64,
    by_tool: BTreeMap<String, usize>,
}

impl SessionStatsTotals {
    fn add_trace(&mut self, t: &TurnTrace, newest_first: bool) {
        self.tir += t.tir_hops.len();
        self.outer += t.client_tool_calls as u64;
        self.prompt += t.prompt_tokens;
        self.peak_prompt = self.peak_prompt.max(t.peak_prompt_tokens);
        self.peak_context = self.peak_context.max(t.context_tokens);
        if t.context_tokens > 0 && (!newest_first || self.latest_context == 0) {
            self.latest_context = t.context_tokens;
        }
        self.cached += t.cached_prompt_tokens;
        self.add_hops(&t.tir_hops);
    }

    fn add_live(&mut self, live: &ActiveTurnTelemetry) {
        self.tir += live.tir_hops.len();
        self.outer += live.client_tool_calls as u64;
        self.prompt += live.prompt_tokens;
        self.peak_prompt = self.peak_prompt.max(live.peak_prompt_tokens);
        self.peak_context = self.peak_context.max(live.last_round_context_tokens);
        if live.last_round_context_tokens > 0 {
            self.latest_context = live.last_round_context_tokens;
        }
        self.cached += live.cached_prompt_tokens;
        self.add_hops(&live.tir_hops);
    }

    fn add_hops(&mut self, hops: &[TirHopRecord]) {
        for hop in hops {
            *self.by_tool.entry(hop.tool.clone()).or_insert(0) += 1;
        }
    }

    fn into_json(self) -> Value {
        let overall_cache_pct = if self.prompt > 0 {
            ((self.cached as f64 / self.prompt as f64) * 1000.0).round() / 10.0
        } else {
            0.0
        };
        json!({
            "native_tir_hops": self.tir,
            "native_tir_by_tool": self.by_tool,
            "outer_harness_tool_calls": self.outer,
            "prompt_tokens": self.prompt,
            "peak_prompt_tokens": self.peak_prompt,
            "peak_context_tokens": self.peak_context,
            "latest_context_tokens": self.latest_context,
            "cached_prompt_tokens": self.cached,
            "cache_hit_pct": overall_cache_pct,
        })
    }
}

fn trace_stats_row(turn: usize, t: &TurnTrace, include_hops: bool) -> Value {
    let mut row = json!({
        "turn": turn,
        "ts": t.ts,
        "session_id": t.session_id,
        "model": t.model,
        "prompt_preview": t.prompt_preview.chars().take(100).collect::<String>(),
        "tir_hop_count": t.tir_hops.len(),
        "tir_tools": tool_counts(&t.tir_hops),
        "outer_tool_calls": t.client_tool_calls,
        "prompt_tokens": t.prompt_tokens,
        "peak_prompt_tokens": t.peak_prompt_tokens,
        "context_tokens": t.context_tokens,
        "cached_prompt_tokens": t.cached_prompt_tokens,
        "cache_hit_pct": cache_hit_pct(t.cached_prompt_tokens, t.prompt_tokens),
        "reasoning_tokens": t.reasoning_tokens,
        "completion_tokens": t.completion_tokens,
        "decode_tok_s": round_1(t.decode_tok_s),
        "kv_rollbacks": t.kv_rollbacks,
        "kv_folds": t.kv_folds,
    });
    if include_hops && !t.tir_hops.is_empty() {
        row["tir_hops"] = json!(t.tir_hops);
    }
    row
}

fn live_stats_row(
    turn: usize,
    session_id: &str,
    live: &ActiveTurnTelemetry,
    include_hops: bool,
) -> Value {
    let mut row = json!({
        "turn": turn,
        "in_flight": true,
        "ts": live.started_at,
        "session_id": session_id,
        "model": live.model,
        "prompt_preview": live.prompt_preview,
        "rounds_completed": live.rounds_completed,
        "tir_hop_count": live.tir_hops.len(),
        "tir_tools": tool_counts(&live.tir_hops),
        "outer_tool_calls": live.client_tool_calls,
        "prompt_tokens": live.prompt_tokens,
        "peak_prompt_tokens": live.peak_prompt_tokens,
        "context_tokens": live.last_round_context_tokens,
        "cached_prompt_tokens": live.cached_prompt_tokens,
        "cache_hit_pct": cache_hit_pct(live.cached_prompt_tokens, live.prompt_tokens),
        "last_round_context_tokens": live.last_round_context_tokens,
        "reasoning_tokens": live.reasoning_tokens,
        "completion_tokens": live.completion_tokens,
        "decode_tok_s": round_1(live.decode_tok_s),
        "kv_rollbacks": live.kv_rollbacks,
        "kv_folds": live.kv_folds,
        "outer_compactions": live.outer_compactions,
        "outer_compaction_tokens_saved": live.outer_compaction_tokens_saved,
    });
    if include_hops && !live.tir_hops.is_empty() {
        row["tir_hops"] = json!(live.tir_hops);
    }
    row
}
