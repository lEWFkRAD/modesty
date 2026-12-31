use super::fast_paths::{
    is_direct_vision_inspect_prompt, is_trivial_greeting_or_phatic, phatic_fast_path_disabled,
    strip_attached_image_markers,
};
use super::message::{system_message, user_message};
use super::policy::TurnVerifyTracker;
use super::round_loop::{TurnCounters, TurnRunner};
use crate::config::{OutputMode, ThinkingLevel};
use crate::decision::TurnRouteVerdict;
use crate::events::StreamEvent;
use crate::history::estimate_tool_schema_tokens_for_profile;
use crate::history::{
    estimate_messages_tokens, sanitize_tool_call_history, strip_completed_turns_ephemera,
};
use crate::llm::BasaltRequestOptions;
use crate::runtime::other_work::TurnActivity;
use crate::runtime::ModestyRuntime;
use crate::scopes::{ScopeDefinition, VerificationProfile};
use crate::store::ChatMessage;
use crate::tool_adapt::ModelProfile;
use anyhow::Result;
use chrono::Utc;
use std::borrow::Cow;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::Mutex;
use uuid::Uuid;
pub(super) struct TurnStartParams<'a> {
    pub(super) session_id: &'a str,
    pub(super) prompt_label: &'a str,
    pub(super) images: Option<Vec<String>>,
    pub(super) model_override: Option<String>,
    pub(super) thinking_override: Option<ThinkingLevel>,
    pub(super) max_tokens_override: Option<u32>,
    pub(super) output_mode_override: Option<OutputMode>,
    pub(super) from_own_app: bool,
    pub(super) written_from: Option<String>,
    pub(super) tx: UnboundedSender<StreamEvent>,
}

struct TurnMessageAssembly<'a> {
    session_id: &'a str,
    prompt_label: &'a str,
    images: Option<Vec<String>>,
    active_scope: Option<&'a ScopeDefinition>,
    active_model: &'a str,
    model_profile: &'a ModelProfile,
    minimal_mode: bool,
    phatic_fast_path: bool,
    vision_fast_path: bool,
    prompt_open_loops: &'a [crate::store::OpenLoop],
    output_mode_override: Option<OutputMode>,
    activity: Option<&'a TurnActivity>,
    written_from: Option<&'a str>,
}

struct MessageComposition<'a> {
    frozen_sys_prompt: String,
    pinned_tail_notes: Vec<(usize, String)>,
    pinned_user_stamps: &'a [(usize, String)],
    sense_prologue: &'a crate::senses::TurnSensePrologue,
    can_pin_last_user: bool,
    proprio_pinned: bool,
    attention_pinned: bool,
    trailing_tail_notes: usize,
    images: Option<Vec<String>>,
    output_mode_overlay: Option<&'static str>,
}

pub(super) async fn prepare_runner<'a>(
    rt: &'a ModestyRuntime,
    params: TurnStartParams<'a>,
    cancel_rx: tokio::sync::watch::Receiver<bool>,
    activity: Option<TurnActivity>,
) -> Result<TurnRunner<'a>> {
    let TurnStartParams {
        session_id,
        prompt_label,
        images,
        model_override,
        thinking_override,
        max_tokens_override,
        output_mode_override,
        from_own_app: _,
        written_from,
        tx,
    } = params;
    let active_scope = rt.resolve_scope(Some(session_id)).await?;
    let scope_name = active_scope.as_ref().map(|s| s.name.clone());
    let mut active_model = match model_override.as_ref() {
        Some(m) if !m.trim().is_empty() => m.trim().to_string(),
        _ => rt.active_model().await,
    };
    let mut active_thinking = match thinking_override {
        Some(lvl) => lvl,
        None => rt.active_thinking_level().await,
    };
    let mut history = rt.sessions.get_messages_for_prompt(session_id, 1).await?;
    let _ = sanitize_tool_call_history(&mut history);
    let prior_history_len = history.len().saturating_sub(1);
    let prior_has_tool_activity = history
        .iter()
        .take(prior_history_len)
        .any(|m| m.role == "tool" || m.tool_calls.is_some());
    let mut ask_router = false;
    let mut route_fast_direct = false;
    let mut phatic_fast_path = false;
    let mut vision_fast_path = false;
    let initial_profile = rt.basalt.model_profile(&active_model);
    let is_qwen4_primary = active_model.eq_ignore_ascii_case("qwen4-35b-a3b");
    let supports_local_fast_paths = is_qwen4_primary
        || (!initial_profile.is_cloud
            && initial_profile.family == crate::tool_adapt::ModelFamily::Glimmer);
    if model_override.is_none()
        && thinking_override.is_none()
        && supports_local_fast_paths
        && prompt_label != "[continued after approval]"
    {
        let clean = strip_attached_image_markers(prompt_label);
        let has_images = images.as_ref().is_some_and(|v| !v.is_empty());
        if has_images && is_direct_vision_inspect_prompt(&clean) {
            tracing::info!(
                session_id,
                model = %active_model,
                "vision inspect fast path (thinking=none, tools=off, native vision)"
            );
            active_thinking = ThinkingLevel::Off;
            vision_fast_path = true;
        } else if !has_images
            && !prior_has_tool_activity
            && active_thinking != ThinkingLevel::Off
            && !phatic_fast_path_disabled()
            && is_trivial_greeting_or_phatic(&clean)
        {
            tracing::info!(
                session_id,
                model = %active_model,
                thinking = active_thinking.as_str(),
                "phatic greeting fast path (reasoning_budget=512, prefix-cached)"
            );
            // Keep the chat's thinking level. Glimmer writes it into the system message, so
            // lowering it here would make the engine read the whole chat again.
            phatic_fast_path = true;
        } else if supports_local_fast_paths
            && rt.config.decision_routing_enabled
            && rt.decision.is_enabled()
            && !prior_has_tool_activity
        {
            ask_router = true;
        }
    }
    let scope_name_str = active_scope
        .as_ref()
        .map(|s| s.name.as_str())
        .unwrap_or("default")
        .to_string();
    let repo_key = derive_repo_key(&rt.config.cwd);
    let no_rsi_export = active_scope.as_ref().is_some_and(|s| s.no_rsi_export)
        || matches!(
            scope_name_str.to_ascii_lowercase().as_str(),
            "accounting" | "personal"
        );
    // The recall does not depend on the router's answer, so it runs while the router and
    // the prompt assembly do. Dropping the set stops it when its result is not needed.
    let mut local_reflexes = Vec::new();
    let mut hindsight_recall = tokio::task::JoinSet::new();
    if !phatic_fast_path
        && !vision_fast_path
        && prompt_label != "[continued after approval]"
        && !repo_key.is_empty()
    {
        local_reflexes = rt
            .rsi
            .query_episodic_reflexes(&scope_name_str, no_rsi_export, None, Some(&repo_key), 2)
            .unwrap_or_default();
        if local_reflexes.is_empty() && !no_rsi_export && !rt.hindsight.base_url.is_empty() {
            let hs = rt.hindsight_for_scope(active_scope.as_ref());
            let query = format!("reflex {repo_key}");
            hindsight_recall.spawn(async move { hs.recall_for_turn(query).await });
        }
    }
    if ask_router {
        let clean = strip_attached_image_markers(prompt_label);
        let has_images = images.as_ref().is_some_and(|v| !v.is_empty());
        if let Some((TurnRouteVerdict::FastDirect, decision_id)) = rt
            .decision
            .route_turn(&clean, has_images, prior_history_len, session_id)
            .await
        {
            if is_qwen4_primary {
                tracing::info!(
                    session_id,
                    decision_id = %decision_id,
                    has_images,
                    prior_history_len,
                    "decision router selected fast_direct -> qwen4-35b-a3b-fast (thinking=none)"
                );
                active_model = "qwen4-35b-a3b-fast".to_string();
            } else {
                tracing::info!(
                    session_id,
                    decision_id = %decision_id,
                    model = %active_model,
                    has_images,
                    prior_history_len,
                    "decision router selected fast_direct -> keeping glimmer model (thinking=none)"
                );
            }
            active_thinking = ThinkingLevel::Off;
            route_fast_direct = true;
        }
    }
    let model_profile = rt.basalt.model_profile(&active_model);
    let minimal_mode = rt.is_minimal_harness_for(&model_profile).await;
    crate::scopes::enforce_scope_model_locality(
        active_scope.as_ref(),
        &active_model,
        &rt.config.base_url,
        &model_profile,
    )?;
    let prompt_open_loops = if rt.config.extension_controls.proactivity_enabled {
        let _ = rt.sessions.expire_stale_open_loops().await;
        rt.sessions
            .list_open_loops_for_prompt(
                active_scope
                    .as_ref()
                    .map(|s| s.name.as_str())
                    .unwrap_or("default"),
                active_scope.as_ref().is_some_and(|s| s.no_rsi_export),
                3,
            )
            .await
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let live_plan = rt.load_plan(session_id).is_some();
    let live_goal = rt.has_active_goal(session_id);
    let live_loops = !prompt_open_loops.is_empty();
    let (tool_plan, tool_goal, tool_loops) = rt
        .session_frozen_tool_flags(session_id, live_plan, live_goal, live_loops)
        .await;
    let basalt_opts = BasaltRequestOptions {
        scope: scope_name.clone(),
        session_header: Some(session_id.to_string()),
        temperature: None,
        disable_tir: vision_fast_path,
        reasoning_budget_tokens_override: phatic_fast_path.then_some(512),
        // Glimmer has no token cap for thinking. It can only leave thinking out, which changes
        // the end of the prompt and nothing before it.
        skip_thinking: phatic_fast_path
            && model_profile.family == crate::tool_adapt::ModelFamily::Glimmer,
        max_tokens_override,
        ..BasaltRequestOptions::default()
    };
    let (messages, turn_user_msgs, outer_kv_tokens_saved, firewall_active, active_user_msg_idx) =
        assemble_turn_messages(
            rt,
            TurnMessageAssembly {
                session_id,
                prompt_label,
                images,
                active_scope: active_scope.as_ref(),
                active_model: &active_model,
                model_profile: &model_profile,
                minimal_mode,
                phatic_fast_path,
                vision_fast_path,
                prompt_open_loops: &prompt_open_loops,
                output_mode_override,
                activity: activity.as_ref(),
                written_from: written_from.as_deref(),
            },
            history,
        )
        .await?;
    // After the prompt, not before it: a plugin that connects in between is then in the tool list,
    // and never missing from both.
    let tools = if vision_fast_path {
        Cow::Owned(Vec::new())
    } else {
        rt.turn_tool_specs_for_profile(
            active_scope.as_ref(),
            tool_plan,
            tool_goal,
            tool_loops,
            &model_profile,
        )
        .await
    };
    let verify_profile = active_scope
        .as_ref()
        .map(|s| s.effective_verification_profile())
        .unwrap_or_else(VerificationProfile::standard);
    let mut initial_counters = TurnCounters::default();
    if !route_fast_direct {
        if !local_reflexes.is_empty() {
            if let Some(hint) = format_reflex_hint_block(&local_reflexes) {
                for r in &local_reflexes {
                    initial_counters.injected_reflex_ids.push(r.id.clone());
                }
                initial_counters.pending_reflex_hint = Some(hint);
            }
        } else if let Some(Ok(Some(raw))) = hindsight_recall.join_next().await {
            let lines: Vec<String> = raw
                .lines()
                .map(str::trim)
                .filter(|l| l.contains("[reflex:"))
                .take(2)
                .map(|l| l.chars().take(130).collect::<String>())
                .collect();
            if !lines.is_empty() {
                let mut msg = format!("[Episodic Reflex]\n{}", lines.join("\n"));
                if msg.chars().count() > 300 {
                    msg = msg.chars().take(300).collect();
                }
                initial_counters.pending_reflex_hint = Some(msg);
            }
        }
    }
    let data_dir = rt.data_dir_path();
    let turn_id = format!(
        "{}-{}",
        Utc::now().format("%Y%m%d%H%M%S"),
        &Uuid::new_v4().to_string()[..6]
    );
    let turn_label: String = prompt_label.chars().take(80).collect();
    let max_rounds = rt.config.max_tool_rounds.clamp(10, 200);
    let tool_schema_tokens =
        estimate_tool_schema_tokens_for_profile(tools.as_ref(), model_profile.is_tir);
    let persisted_max_msg_id = rt
        .sessions
        .latest_message_id(session_id)
        .await
        .ok()
        .flatten();
    Ok(TurnRunner {
        rt,
        sid: session_id,
        prompt_label,
        tx,
        cancel_rx,
        active_scope,
        scope_name,
        scope_str: scope_name_str,
        repo_key,
        no_rsi_export,
        model: active_model,
        thinking: active_thinking,
        fast_direct: route_fast_direct,
        mp: model_profile,
        minimal_mode,
        has_plan: live_plan,
        has_goal: live_goal,
        tools,
        opts: basalt_opts,
        profile: verify_profile,
        tracker: TurnVerifyTracker::default(),
        msgs: messages,
        c: initial_counters,
        started_at: std::time::Instant::now(),
        started_iso: Utc::now().to_rfc3339(),
        data_dir,
        turn_id,
        turn_label,
        outer_saved: outer_kv_tokens_saved,
        firewall: firewall_active,
        prior_tool: prior_has_tool_activity,
        max_rounds,
        cp_created: Arc::new(AtomicBool::new(false)),
        cp_lock: Arc::new(Mutex::new(())),
        base_len: 0,
        turn_user_msgs,
        compact_threshold: 0,
        tool_schema_tokens,
        pending_resource_meter: None,
        persisted_max_msg_id,
        active_user_msg_idx,
        unpersisted_draft_indices: Vec::new(),
        shown_draft: None,
        activity,
    })
}
async fn assemble_turn_messages(
    rt: &ModestyRuntime,
    ctx: TurnMessageAssembly<'_>,
    mut history: Vec<ChatMessage>,
) -> Result<(Vec<ChatMessage>, usize, u64, bool, Option<usize>)> {
    let TurnMessageAssembly {
        session_id,
        prompt_label,
        images,
        active_scope,
        active_model,
        model_profile,
        minimal_mode,
        phatic_fast_path,
        vision_fast_path,
        prompt_open_loops,
        output_mode_override,
        activity,
        written_from,
    } = ctx;
    let (frozen_sys_prompt, memory_delta) = rt
        .session_system_prompt_and_memory_delta_for_profile(session_id, active_scope, model_profile)
        .await;
    let tail_open_loops: &[crate::store::OpenLoop] = if phatic_fast_path || vision_fast_path {
        &[]
    } else {
        prompt_open_loops
    };
    let mut dynamic_tail_note = rt.build_dynamic_tail_context_with_loops(
        session_id,
        memory_delta.as_deref(),
        model_profile.is_tir && !minimal_mode,
        tail_open_loops,
        rt.goal_note_outdated(session_id, &history),
    );
    if phatic_fast_path {
        dynamic_tail_note = Some(append_note(
            dynamic_tail_note,
            "[Conversational greeting — reply briefly and naturally without calling tools.]",
        ));
    } else if vision_fast_path {
        dynamic_tail_note = Some(append_note(
            dynamic_tail_note,
            "[Direct visual inspection — the image is already attached to your native vision input. Describe or answer directly from what you see without calling terminal, python, or external vision tools.]",
        ));
    }
    let outer_kv_tokens_saved =
        strip_completed_turns_ephemera(&mut history, model_profile.renders_past_reasoning());
    let insert_idx =
        if !history.is_empty() && history.last().map(|m| m.role.as_str()) == Some("user") {
            history.len() - 1
        } else {
            history.len()
        };
    let pinned_tail_notes =
        rt.resolve_pinned_tail_notes(session_id, history.len(), insert_idx, dynamic_tail_note);
    let turn_user_msgs = history
        .iter()
        .rposition(|m| m.role == "user")
        .map_or(0, |request| {
            1 + pinned_tail_notes
                .iter()
                .filter(|(idx, _)| *idx > request)
                .count()
        });
    let mut other_work = None;
    let mut people = None;
    let sense_prologue = if prompt_label == "[continued after approval]" {
        crate::senses::TurnSensePrologue::default()
    } else {
        let ctx_tokens_est = estimate_messages_tokens(&history);
        let persisted_prev_wall = rt
            .sessions
            .previous_message_wall_time(session_id)
            .await
            .ok()
            .flatten();
        if !phatic_fast_path && !vision_fast_path {
            other_work = rt
                .other_work_block(session_id, activity, active_scope, persisted_prev_wall)
                .await;
            // Only for the owner: where several people share a Modesty, the names are private.
            if activity.is_some_and(|a| a.own_app) {
                people = history
                    .get(insert_idx)
                    .and_then(|ask| crate::peers::people_note(rt, &ask.content, active_scope));
            }
        }
        let basalt_cached = rt.basalt.cached_status().map(|(_, s)| s);
        let runtime_state = rt
            .collect_runtime_body_state(
                Some(session_id),
                active_model,
                active_scope.map(|s| s.name.as_str()),
                false,
            )
            .await;
        rt.senses
            .evaluate_turn_prologue(
                session_id,
                persisted_prev_wall,
                &rt.config.cwd,
                basalt_cached,
                runtime_state,
                ctx_tokens_est,
            )
            .await
    };
    let can_pin_last_user = insert_idx < history.len();
    let mut pinned_parts: Vec<&str> = Vec::with_capacity(4);
    if can_pin_last_user && sense_prologue.pin_chrono {
        if let Some(ref block) = sense_prologue.chrono_block {
            if !block.is_empty() {
                pinned_parts.push(block.as_str());
            }
        }
    }
    let proprio_pinned = can_pin_last_user && sense_prologue.proprio_block.is_some();
    if proprio_pinned {
        if let Some(ref block) = sense_prologue.proprio_block {
            if !block.is_empty() {
                pinned_parts.push(block.as_str());
            }
        }
    }
    let attention_pinned = can_pin_last_user && sense_prologue.attention_block.is_some();
    if attention_pinned {
        if let Some(ref block) = sense_prologue.attention_block {
            if !block.is_empty() {
                pinned_parts.push(block.as_str());
            }
        }
    }
    if let Some(block) = other_work.as_deref().filter(|_| can_pin_last_user) {
        pinned_parts.push(block);
    }
    if let Some(block) = people.as_deref().filter(|_| can_pin_last_user) {
        pinned_parts.push(block);
    }
    let place = written_from.and_then(written_from_note);
    if let Some(block) = place.as_deref().filter(|_| can_pin_last_user) {
        pinned_parts.push(block);
    }
    let combined_stamp = (!pinned_parts.is_empty()).then(|| pinned_parts.join("\n\n"));
    let pinned_user_stamps =
        rt.resolve_pinned_user_stamps(session_id, history.len(), insert_idx, combined_stamp);
    rt.save_session_prompt_pins(session_id).await;
    let firewall_active =
        sense_prologue.proprio_signal_fired && rt.senses.proprio_config().firewall_enabled;
    let history_len = history.len();
    let trailing_tail_notes = pinned_tail_notes
        .iter()
        .filter(|(idx, _)| *idx >= history_len)
        .count();
    let output_mode_overlay = output_mode_override.and_then(OutputMode::turn_suffix_overlay);
    let messages = compose_messages(
        history,
        MessageComposition {
            frozen_sys_prompt,
            pinned_tail_notes,
            pinned_user_stamps: &pinned_user_stamps,
            sense_prologue: &sense_prologue,
            can_pin_last_user,
            proprio_pinned,
            attention_pinned,
            trailing_tail_notes,
            images,
            output_mode_overlay,
        },
    );
    let search_end = messages.len().saturating_sub(trailing_tail_notes);
    let active_user_msg_idx = if search_end > 1 {
        messages[1..search_end]
            .iter()
            .rposition(|m| m.role == "user")
            .map(|rel| 1 + rel)
    } else {
        None
    };
    Ok((
        messages,
        turn_user_msgs,
        outer_kv_tokens_saved,
        firewall_active,
        active_user_msg_idx,
    ))
}
/// Tells the model that the user sits at another computer than the one its tools run on.
fn written_from_note(place: &str) -> Option<String> {
    let words: Vec<&str> = place.split_whitespace().collect();
    let place: String = words
        .join(" ")
        .chars()
        .filter(|c| !matches!(c, '<' | '>'))
        .take(300)
        .collect();
    (!place.is_empty()).then(|| {
        format!(
            "<written-from>\nThe user wrote this message on another computer: {place}. With \"here\" and \"this computer\" they mean that one. Your tools run on your own computer.\n</written-from>"
        )
    })
}
fn append_note(existing: Option<String>, note: &str) -> String {
    match existing {
        Some(existing) => format!("{existing}\n\n{note}"),
        None => note.to_string(),
    }
}
fn compose_messages(history: Vec<ChatMessage>, comp: MessageComposition<'_>) -> Vec<ChatMessage> {
    let MessageComposition {
        frozen_sys_prompt,
        pinned_tail_notes,
        pinned_user_stamps,
        sense_prologue,
        can_pin_last_user,
        proprio_pinned,
        attention_pinned,
        trailing_tail_notes,
        images,
        output_mode_overlay,
    } = comp;
    let mut messages = Vec::with_capacity(history.len() + pinned_tail_notes.len() + 16);
    messages.push(system_message(frozen_sys_prompt));
    let mut notes = pinned_tail_notes.into_iter().peekable();
    for (idx, mut msg) in history.into_iter().enumerate() {
        while notes.peek().is_some_and(|(n_idx, _)| *n_idx <= idx) {
            if let Some((_, tail_ctx)) = notes.next() {
                messages.push(user_message(tail_ctx));
            }
        }
        if msg.role == "user" {
            for (s_idx, stamp) in pinned_user_stamps {
                if *s_idx == idx {
                    if !msg.content.is_empty() {
                        msg.content.push_str("\n\n");
                    }
                    msg.content.push_str(stamp);
                }
            }
        }
        messages.push(msg);
    }
    for (_, tail_ctx) in notes {
        messages.push(user_message(tail_ctx));
    }
    let target_end = messages.len().saturating_sub(trailing_tail_notes);
    let target_user_idx = if target_end > 1 {
        messages[1..target_end]
            .iter()
            .rposition(|m| m.role == "user")
            .map(|rel| 1 + rel)
    } else {
        None
    }
    .or_else(|| messages.iter().rposition(|m| m.role == "user"));
    if let Some(u_idx) = target_user_idx {
        let last_user = &mut messages[u_idx];
        let append = |content: &mut String, block: &str| {
            if !content.is_empty() {
                content.push_str("\n\n");
            }
            content.push_str(block);
        };
        if !sense_prologue.pin_chrono || !can_pin_last_user {
            if let Some(ref block) = sense_prologue.chrono_block {
                append(&mut last_user.content, block);
            }
        }
        if !proprio_pinned {
            if let Some(ref block) = sense_prologue.proprio_block {
                append(&mut last_user.content, block);
            }
        }
        if !attention_pinned {
            if let Some(ref block) = sense_prologue.attention_block {
                append(&mut last_user.content, block);
            }
        }
        if let Some(overlay) = output_mode_overlay {
            append(&mut last_user.content, overlay);
        }
    }
    if let Some(imgs) = images.filter(|v| !v.is_empty()) {
        if let Some(u_idx) = target_user_idx {
            messages[u_idx].images = Some(imgs);
        }
    }
    messages
}

pub(super) fn derive_repo_key(cwd: &str) -> String {
    let trimmed = cwd.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let start = std::path::Path::new(trimmed);
    let home = dirs::home_dir();
    let mut cur = Some(start);
    let mut chosen: Option<&std::path::Path> = None;
    while let Some(dir) = cur {
        if dir.join(".git").exists() {
            chosen = Some(dir);
            break;
        }
        if let Some(ref h) = home {
            if dir == h.as_path() {
                break;
            }
        }
        cur = dir.parent();
    }
    let target = chosen.unwrap_or(start);
    target
        .file_name()
        .map(|n| n.to_string_lossy().chars().take(64).collect())
        .unwrap_or_default()
}

pub(super) fn format_reflex_hint_block(reflexes: &[modesty_rsi::EpisodicReflex]) -> Option<String> {
    if reflexes.is_empty() {
        return None;
    }
    let mut out = String::from("[Episodic Reflex]");
    let mut count = 0usize;
    for r in reflexes.iter().take(2) {
        let hint = r.hint_text.trim();
        if hint.is_empty() {
            continue;
        }
        let line = if r.tool_name.is_empty() {
            format!("\n- {hint}")
        } else {
            format!("\n- {}: {hint}", r.tool_name)
        };
        let candidate = format!("{out}{line}");
        if candidate.chars().count() <= 300 {
            out = candidate;
            count += 1;
        } else if count == 0 {
            let avail = 300usize.saturating_sub(out.chars().count() + 1);
            let clipped: String = line.chars().take(avail).collect();
            out.push_str(&clipped);
            count += 1;
            break;
        }
    }
    (count > 0).then_some(out)
}
