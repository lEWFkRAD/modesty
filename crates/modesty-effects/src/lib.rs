//! After-Effects execution: tiered verification policy, atomic verified-diff
//! applier with backup snapshots, approval queue, and append-only SQLite audit log.

mod audit;
mod checks;
mod command_rules;
mod delete_card;
mod diff;
mod engine;
pub mod evolve;
mod folder_deletes;
mod hooks;
mod kept;
mod policy;
mod shell;
mod slow_hint;
mod ssrf;
mod web;
mod web_cache;

#[cfg(test)]
mod tests;

pub use audit::{
    compute_audit_hash, sha256_hex, AuditLog, AuditRecord, AuditVerifyReport, AUDIT_GENESIS_HASH,
};
pub use checks::{check_result, is_verification_command, result_of, PIPED_STATUS_NOTE};
pub use command_rules::BlockedCommand;
pub use delete_card::{DeleteCard, DeleteItem};
pub use diff::apply_unified_diff;
pub use engine::{EffectEngine, EffectHeartbeat, STILL_RUNNING_NOTE};
pub use hooks::{
    glob_match, trust_repo_hooks, HookDef, HookEngine, HookEvent, HookResult, HookShell,
};
pub use policy::{
    normalize_lexical, EffectDecision, EffectOutcome, EffectPolicy, EffectRequest, PendingApproval,
    RiskTier, DEFAULT_EXEC_TIMEOUT_SECS, MAX_EXEC_TIMEOUT_SECS,
};
#[cfg(unix)]
pub use shell::signal_process_group;
pub use shell::{
    build_shell_command, build_sync_shell_command, expand_path, kill_process_tree,
    path_contains_component_subsequence, terminate_process_group,
};
pub use ssrf::{is_blocked_ip, validate_public_url};
pub use web::{
    format_search_results, parse_searxng_json, try_search, try_search_key, SearchApiKeys,
    SearchKeyProblem, WebSearchHit,
};
pub use web_cache::{WebCache, WEB_CACHE_TTL_SECS};
