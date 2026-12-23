//! Modesty core runtime — Basalt-native agent harness.
//!
//! Basalt TIR v4 (`kernel_merge`), SSE streaming, TIR event parsing,
//! SQLite+FTS5 session store, and after-effects / plugins / RSI orchestration.

pub mod bg_tasks;
pub mod bm_qualify;
pub mod checkpoints;
pub mod config;
pub mod decision;
pub mod github_update;
pub mod updates;
pub use modesty_llm::builtin_tools;
pub use modesty_llm::builtin_tools::{
    BuiltinBaseMutability, BuiltinTool, BuiltinToolMeta, ALL_BUILTIN_TOOLS,
};
pub use modesty_llm::events;
pub mod history;
pub use modesty_jobs as jobs;
pub use modesty_llm as llm;
pub mod memory;
pub mod orders;
pub mod parallel_tools;
pub mod peers;
pub mod personas;
pub mod runtime;
pub mod scopes;
pub mod senses;
pub mod sentinel;
pub mod sites;
pub mod store;
pub mod subagents;
pub use modesty_llm::tool_adapt;
pub mod tools_builtin;
pub mod watchstander;

#[cfg(test)]
mod tests;

#[cfg(test)]
#[path = "harness_tests.rs"]
mod harness_iteration_tests;

#[cfg(test)]
mod tir_contract_tests;

pub use bg_tasks::{BackgroundTaskInfo, BackgroundTaskManager, BackgroundTaskOutput};
pub use checkpoints::{CheckpointInfo, CheckpointManager, CheckpointRestoreResult};
pub use config::{
    extract_router_keys_from_vault, extract_search_keys_from_vault, resolve_secret_handle,
    ExtensionControlsConfig, HarnessMode, ModelInfo, ModestyConfig, OutputMode, RouterApiKeys,
    ThinkingLevel, PLAIN_STE100_OVERLAY_HEADER,
};
pub use decision::{
    DecisionCandidate, DecisionClient, DecisionOutcome, DecisionPriority, DecisionRecord,
    SentinelTriageVerdict, TurnRouteVerdict,
};
pub use events::{
    AskUserResponse, BasaltStatus, GoalLogEntry, GoalState, PlanState, PlanStep, StreamEvent,
    TirEventParser, TodoItem,
};
pub use github_update::{
    check_github_release, check_github_release_for_target, github_asset_candidates,
    github_desktop_assets_candidates, github_desktop_binary_candidates, install_github_release,
    parse_sha256_from_checksum_text, resolve_github_token, validate_github_repo,
    DesktopAssetsInstallResult, DesktopBinaryInstallResult, GithubInstallOptions,
    GithubInstallResult, GithubReleaseAsset, GithubReleaseCheck, UpdateProgressEvent,
    DEFAULT_GITHUB_API_URL, DEFAULT_GITHUB_REPO,
};
pub use history::{
    clean_generated_session_title, extract_live_html_draft, fold_completed_turns_history,
    fold_completed_turns_history_with_stats, fold_completed_turns_history_with_todos,
    sanitize_tool_call_history, strip_completed_turns_ephemera,
};
pub use llm::{
    is_context_overflow_error, is_context_overflow_text, BasaltClient, BasaltRequestOptions,
    BoxFuture, LlmClientConfig, LlmError, LlmTransport, ToolCall, TurnCompletion,
};
pub use memory::{
    load_repo_rules, offload_large_tool_output, parse_skill_frontmatter, HindsightClient,
    HindsightStatus, MemorySnapshot, SkillEntry, SkillRegistry,
};
pub use orders::{
    effective_initiative_tier, is_within_quiet_hours, parse_quiet_hours, parse_trigger,
    DeliveryPolicy, InitiativeTier, OrderTrigger, OrdersDefaults, OrdersFile, OrdersSnapshot,
    StandingOrder, ALLOWED_TIER2_ACTIONS, DEFAULT_ORDERS_MD, DEFAULT_STANDING_ORDERS_TOML,
};
pub use parallel_tools::{
    BatchCallDescriptor, BatchConflict, BatchExecutionReport, CallSlotOutcome, PluginCallTarget,
    ToolBatchWave, ToolMutability,
};
pub use personas::{persona_by_name, persona_names, Persona};
pub use runtime::{
    annotate_plugin_tool_read_only, ModestyRuntime, PublicQaOptions, PublicQaReply,
    RuntimeMilestoneEffector, TurnOverrides,
};
pub(crate) use scopes::resolve_tool_path;
pub use scopes::{
    enforce_scope_path_for_def, enforce_scope_plugin_for_def, extract_diff_target_paths,
    is_verification_command, resolve_path_for_scope, should_record_rsi_for_scope, ScopeDefinition,
    ScopesFile, VerificationMode, VerificationProfile,
};
pub use senses::{
    scrub_leaked_self_narration, BodySnapshot, ChronoceptionConfig, ChronoceptionEngine,
    DashboardRollup, DiskReading, GpuReading, HeartbeatMode, LoadReading, MemoryReading,
    NativeHardwareSnapshot, NetworkReading, ProprioceptionConfig, ProprioceptionEngine,
    RuntimeBodyState, SenseHub, TurnSensePrologue,
};
pub use sentinel::{extract_unified_diff, NewSentinelCase, SentinelCase};
pub use sites::{
    AdoptSiteRequest, CreateSiteRequest, LiveServeRoute, RouteMode, SiteExposure, SiteKind,
    SiteLogsResult, SiteProcessState, SiteProcessStatus, SiteRecord, SiteSource, SiteView,
    SitesSnapshot, TailscaleHostStatus, TailscaleSitesManager, UpdateSiteRequest,
};
pub use store::{
    normalize_session_origin, ChatMessage, NewOpenLoop, OpenLoop, SentinelSuppressionRule,
    SessionStore, SessionSummary,
};
pub use subagents::{
    filter_tools_for_subagent, filter_tools_for_subagent_with_allowlist,
    filter_tools_for_subagent_with_policy, resolve_subagent_persona_prompt, subagent_is_read_only,
    SubagentControl, SubagentDetail, SubagentInfo, SubagentLiveEvent, SubagentManager,
    SubagentSpawnRequest, SubagentSteeringMsg, SubagentSummaryCounts, SubagentTraceEvent,
    ToolAllowlist, SUBAGENT_MAX_CONCURRENT, SUBAGENT_MAX_DEPTH,
};
pub use tool_adapt::{ModelFamily, ModelProfile, ProviderKind};
pub use tools_builtin::{BuiltinToolExecutor, ToolExecutionContext};
pub use updates::{
    canonical_manifest_signing_bytes, current_desktop_platform, current_server_platform,
    derive_key_id, evaluate_update_check, find_matching_release,
    generate_and_write_signing_key_file, generate_update_signing_key, install_staged_binary,
    is_newer_version, load_manifest, load_manifest_verified, normalize_channel, normalize_platform,
    platform_candidates, publish_release, resolve_registered_artifact, save_manifest, sha256_bytes,
    sha256_file, sign_manifest_file, sign_manifest_from_key_file, sign_manifest_with_pem,
    validate_segment, verify_manifest_for_client, verify_manifest_signature,
    verify_manifest_signature_with_keys, verify_manifest_signature_with_verifying_keys,
    verify_required_sha256_file, verify_sha256_file, GeneratedUpdateSigningKey, LatestReleaseInfo,
    ManifestVerifyMode, PinnedUpdateKey, PublishReleaseInput, ReleaseArtifact, UpdateCheckRequest,
    UpdateCheckResponse, UpdateVerifyingKey, UpdatesManifest, DEFAULT_UPDATE_CHANNEL,
    MANIFEST_SIGNING_ALG, MANIFEST_SIGNING_DOMAIN, PINNED_RELEASE_KEYS, UPDATES_SCHEMA_VERSION,
};
pub use watchstander::{
    acquire_watch_lease, is_order_due, SensorFinding, WatchBudgetState, WatchContext,
    WatchLeaseGuard, WatchTelemetrySnapshot, WatchTickOptions, WatchTickReport,
    DEFAULT_BG_MAX_TEMP_C,
};

/// Read-only snapshot of Modesty's composed system prompt, optional pinned RSI
/// guardrails block, and active tool schemas for offline/A-B eval gating.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RsiPromptSpec {
    pub model: String,
    pub harness_mode: HarnessMode,
    pub is_cloud: bool,
    pub is_tir: bool,
    pub base_system_prompt: String,
    pub system_prompt: String,
    pub pinned_guardrails_block: Option<String>,
    pub tools: Vec<serde_json::Value>,
}

/// Trim surrounding whitespace and clip to `max_chars` Unicode scalar values,
/// appending `" [...]"` when truncated.
pub(crate) fn truncate_with_ellipsis(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_string()
    } else {
        let mut out: String = trimmed.chars().take(max_chars).collect();
        out.push_str(" [...]");
        out
    }
}
