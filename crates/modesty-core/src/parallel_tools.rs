//! Parallel tool-call batch planner, conflict detector, and cancellable wave executor
//! for the Modesty harness agent loop (MOD-76 Part B).
//!
//! Safety invariants:
//! - Only strictly read-only, independent calls are eligible for concurrent execution.
//! - Writes, terminal/shell commands, and destructive operations always serialize
//!   (`ToolBatchWave::Serial`) and never run concurrently with siblings.
//! - Non-read-only MCP plugin calls to *distinct* servers may run concurrently in a
//!   `ToolBatchWave::PluginLane`; calls to the *same* server are split into successive lanes,
//!   so per-server ordering is preserved and same-server calls never overlap. A lane is still a
//!   barrier: it runs after every earlier wave and before every later one.
//! - Results are always returned in original emitted call order regardless of completion order.
//! - Mid-batch cancellation records per-call outcome: `Completed`, `Cancelled`, or `NotRun`.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use tokio::sync::{watch, Mutex, Semaphore};

use crate::{resolve_path_for_scope, resolve_tool_path};

pub const DEFAULT_MAX_PARALLEL_TOOL_CALLS: usize = 8;
pub const DEFAULT_TOOL_CALL_TIMEOUT_SECS: u64 = 120;

/// Coarse mutability classification used to decide parallel eligibility and conflict rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolMutability {
    /// Strictly read-only, side-effect-free call eligible for concurrent wave execution.
    ReadOnly,
    /// Targets a specific file or directory for mutation (`write_file`, `edit_file`).
    FileWrite,
    /// Arbitrary or global side effect (terminal, diff, rebuild, messaging, mutating MCP, unknown).
    GlobalSideEffect,
}

/// Metadata extracted for a single tool call in an assistant batch before wave planning.
#[derive(Debug, Clone)]
pub struct BatchCallDescriptor {
    pub index: usize,
    pub tool_name: String,
    pub mutability: ToolMutability,
    /// Resolved target path when this call reads or writes a filesystem path.
    pub target_path: Option<PathBuf>,
    /// True if this call targets the filesystem as a read (`read_file`, `search_files`, `list_dir`).
    pub is_file_read: bool,
    /// MCP server (plugin) name when this call is a plugin tool call resolved from trusted
    /// registry metadata. Distinct servers may run concurrently; the same server stays ordered.
    pub plugin: Option<String>,
    /// True if already short-circuited by loop guard or malformed JSON before execution.
    pub loop_blocked: bool,
}

/// Trusted MCP plugin call target resolved from registry/manifest metadata (never from LLM args).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginCallTarget {
    /// MCP server (plugin) name that owns the tool.
    pub plugin: String,
    /// True only when the server's `annotations.readOnlyHint` or the manifest
    /// `read_only_tools` list marks the tool read-only.
    pub read_only: bool,
}

/// Detected conflict between two calls in the same assistant batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchConflict {
    pub call_index: usize,
    pub conflicting_with: usize,
    pub reason: String,
}

/// Ordered execution unit produced by [`plan_tool_batch_waves`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolBatchWave {
    /// Consecutive read-only (or fast-fail loop-blocked) calls that may run concurrently
    /// up to the configured semaphore concurrency cap.
    Parallel(Vec<usize>),
    /// Non-read-only MCP plugin calls to *distinct* servers that may run concurrently, up to the
    /// same concurrency cap. Consecutive calls to the same server land in successive lanes, so
    /// per-server ordering is preserved and same-server calls never overlap.
    PluginLane(Vec<usize>),
    /// Side-effecting call that runs strictly alone, after all prior waves complete and
    /// before any subsequent wave starts.
    Serial(usize),
}

/// Per-call lifecycle outcome returned by [`execute_waves_cancellable`].
#[derive(Debug)]
pub enum CallSlotOutcome<T> {
    /// Call completed normally (or returned its own tool error / timeout) before cancellation.
    Completed(T),
    /// Call had already started running when turn cancellation fired.
    Cancelled,
    /// Call never started because turn cancellation fired before it acquired a run slot.
    NotRun,
}

/// Aggregate result of running all waves in a batch.
#[derive(Debug)]
pub struct BatchExecutionReport<T> {
    /// One entry per input call, strictly in original emitted call order (`0..total_calls`).
    pub outcomes: Vec<CallSlotOutcome<T>>,
    /// True if turn cancellation interrupted the batch.
    pub cancelled: bool,
}

/// Returns true if two normalized filesystem paths are identical or one is an ancestor of the other.
pub fn paths_overlap(a: &Path, b: &Path) -> bool {
    a == b || a.starts_with(b) || b.starts_with(a)
}

/// Classify a normalized tool call's mutability fail-closed.
///
/// For MCP plugin tools (`plugin_read_only`), only `Some(true)` is treated as `ReadOnly`.
/// Any unknown tool defaults to `GlobalSideEffect` (never parallelized silently).
pub fn classify_tool_mutability(
    tool_name: &str,
    args: &Value,
    plugin_read_only: Option<bool>,
) -> ToolMutability {
    if let Some(ro) = plugin_read_only {
        return if ro {
            ToolMutability::ReadOnly
        } else {
            ToolMutability::GlobalSideEffect
        };
    }
    // Unknown tools fail closed to GlobalSideEffect (never parallelized silently).
    let Some(tool) = crate::BuiltinTool::from_name(tool_name) else {
        return ToolMutability::GlobalSideEffect;
    };
    match tool.meta().base_mutability {
        crate::BuiltinBaseMutability::ReadOnly => ToolMutability::ReadOnly,
        crate::BuiltinBaseMutability::FileWrite => ToolMutability::FileWrite,
        crate::BuiltinBaseMutability::GlobalSideEffect => ToolMutability::GlobalSideEffect,
        crate::BuiltinBaseMutability::ActionDependent => {
            let action = args
                .get("action")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_ascii_lowercase());
            let read_only = match tool {
                crate::BuiltinTool::Memory => matches!(
                    action.as_deref(),
                    None | Some("read")
                        | Some("get")
                        | Some("list")
                        | Some("search")
                        | Some("view")
                ),
                crate::BuiltinTool::Job => matches!(
                    action.as_deref(),
                    Some("list") | Some("status") | Some("inspect") | Some("events") | Some("tail")
                ),
                crate::BuiltinTool::BgTask => matches!(
                    action.as_deref(),
                    Some("list") | Some("status") | Some("logs") | Some("tail") | Some("output")
                ),
                crate::BuiltinTool::Subagent => matches!(
                    action.as_deref(),
                    Some("list") | Some("status") | Some("inspect")
                ),
                crate::BuiltinTool::TailscaleSite => matches!(
                    action.as_deref(),
                    Some("list") | Some("status") | Some("get") | Some("logs")
                ),
                crate::BuiltinTool::Plan
                | crate::BuiltinTool::Todo
                | crate::BuiltinTool::TodoList => {
                    matches!(
                        action.as_deref(),
                        Some("read") | Some("list") | Some("get") | Some("status")
                    )
                }
                // Any tool misclassified as action-dependent fails closed.
                _ => false,
            };
            if read_only {
                ToolMutability::ReadOnly
            } else {
                ToolMutability::GlobalSideEffect
            }
        }
    }
}

/// Extract and canonicalize the target path for file-read or file-write tools.
pub fn extract_file_target_path(
    default_cwd: &str,
    tool_name: &str,
    args: &Value,
) -> Option<PathBuf> {
    let raw_path_opt = args
        .get("path")
        .or_else(|| args.get("file_path"))
        .or_else(|| args.get("repo_dir"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let effective_raw = match raw_path_opt {
        Some(r) => r,
        None if matches!(tool_name, "search_files" | "list_dir") => ".",
        None => return None,
    };
    Some(resolve_path_for_scope(&resolve_tool_path(
        default_cwd,
        effective_raw,
    )))
}

/// Build a [`BatchCallDescriptor`] for a single normalized tool call.
///
/// `plugin_target` carries the MCP server name and read-only flag resolved from trusted
/// registry metadata for `mcp__server__tool` / `mcp_plugin(action="call")` calls. It is
/// `None` for every non-MCP tool, and for MCP calls whose server could not be resolved
/// (those stay fail-closed on the `Serial` path).
pub fn describe_batch_call(
    index: usize,
    default_cwd: &str,
    tool_name: &str,
    args: &Value,
    plugin_target: Option<&PluginCallTarget>,
    loop_blocked: bool,
) -> BatchCallDescriptor {
    let mutability = classify_tool_mutability(tool_name, args, plugin_target.map(|t| t.read_only));
    let is_file_read = matches!(
        tool_name,
        "read_file" | "view_image" | "search_files" | "list_dir"
    );
    let target_path = if is_file_read || mutability == ToolMutability::FileWrite {
        extract_file_target_path(default_cwd, tool_name, args)
    } else {
        None
    };
    BatchCallDescriptor {
        index,
        tool_name: tool_name.to_string(),
        mutability,
        target_path,
        is_file_read,
        plugin: plugin_target.map(|t| t.plugin.clone()),
        loop_blocked,
    }
}

/// Detect all intra-batch data/side-effect conflicts (overlapping writes, read depending on a
/// sibling write on an overlapping path, missing write path, or global side effects).
pub fn detect_batch_conflicts(descriptors: &[BatchCallDescriptor]) -> Vec<BatchConflict> {
    let mut conflicts = Vec::new();
    let mut prior_writes: Vec<(usize, Option<&Path>)> = Vec::new();
    let mut prior_reads: Vec<(usize, Option<&Path>)> = Vec::new();
    let mut prior_globals: Vec<(usize, Option<&str>)> = Vec::new();

    for d in descriptors {
        if d.loop_blocked {
            continue;
        }
        match d.mutability {
            ToolMutability::FileWrite => {
                for &(prev_idx, prev_path) in &prior_writes {
                    let overlaps = match (prev_path, d.target_path.as_deref()) {
                        (Some(a), Some(b)) => paths_overlap(a, b),
                        _ => true,
                    };
                    if overlaps {
                        conflicts.push(BatchConflict {
                            call_index: d.index,
                            conflicting_with: prev_idx,
                            reason: format!(
                                "overlapping file write ({}) with earlier write #{}",
                                d.tool_name, prev_idx
                            ),
                        });
                    }
                }
                for &(prev_idx, prev_path) in &prior_reads {
                    let overlaps = match (prev_path, d.target_path.as_deref()) {
                        (Some(a), Some(b)) => paths_overlap(a, b),
                        (None, _) => true,
                        (Some(_), None) => true,
                    };
                    if overlaps {
                        conflicts.push(BatchConflict {
                            call_index: d.index,
                            conflicting_with: prev_idx,
                            reason: format!(
                                "file write ({}) overlaps earlier read #{}",
                                d.tool_name, prev_idx
                            ),
                        });
                    }
                }
                for &(prev_idx, _) in &prior_globals {
                    conflicts.push(BatchConflict {
                        call_index: d.index,
                        conflicting_with: prev_idx,
                        reason: format!(
                            "file write ({}) follows global side-effect #{}",
                            d.tool_name, prev_idx
                        ),
                    });
                }
                prior_writes.push((d.index, d.target_path.as_deref()));
            }
            ToolMutability::GlobalSideEffect => {
                for &(prev_idx, _) in &prior_writes {
                    conflicts.push(BatchConflict {
                        call_index: d.index,
                        conflicting_with: prev_idx,
                        reason: format!(
                            "global side-effect ({}) follows file write #{}",
                            d.tool_name, prev_idx
                        ),
                    });
                }
                for &(prev_idx, _) in &prior_reads {
                    conflicts.push(BatchConflict {
                        call_index: d.index,
                        conflicting_with: prev_idx,
                        reason: format!(
                            "global side-effect ({}) follows file read #{}",
                            d.tool_name, prev_idx
                        ),
                    });
                }
                for &(prev_idx, prev_plugin) in &prior_globals {
                    // MCP calls to two different servers are independent and may share a plugin
                    // lane; two calls to the same server (or any non-MCP global) still conflict.
                    if let (Some(a), Some(b)) = (prev_plugin, d.plugin.as_deref()) {
                        if a != b {
                            continue;
                        }
                    }
                    conflicts.push(BatchConflict {
                        call_index: d.index,
                        conflicting_with: prev_idx,
                        reason: format!(
                            "global side-effect ({}) follows global side-effect #{}",
                            d.tool_name, prev_idx
                        ),
                    });
                }
                prior_globals.push((d.index, d.plugin.as_deref()));
            }
            ToolMutability::ReadOnly => {
                if d.is_file_read {
                    for &(prev_idx, prev_path) in &prior_writes {
                        let overlaps = match (prev_path, d.target_path.as_deref()) {
                            (Some(a), Some(b)) => paths_overlap(a, b),
                            (None, _) => true,
                            (Some(_), None) => false,
                        };
                        if overlaps {
                            conflicts.push(BatchConflict {
                                call_index: d.index,
                                conflicting_with: prev_idx,
                                reason: format!(
                                    "file read ({}) depends on earlier write #{}",
                                    d.tool_name, prev_idx
                                ),
                            });
                        }
                    }
                    for &(prev_idx, _) in &prior_globals {
                        conflicts.push(BatchConflict {
                            call_index: d.index,
                            conflicting_with: prev_idx,
                            reason: format!(
                                "file read ({}) follows global side-effect #{}",
                                d.tool_name, prev_idx
                            ),
                        });
                    }
                    prior_reads.push((d.index, d.target_path.as_deref()));
                }
            }
        }
    }
    conflicts
}

/// Partition an ordered batch of tool calls into ordered execution waves:
/// - Consecutive read-only (or loop-blocked fast-fail) calls group into `ToolBatchWave::Parallel`.
/// - Consecutive non-read-only MCP plugin calls to *distinct* servers group into
///   `ToolBatchWave::PluginLane` so one slow server cannot queue another server's call. A repeat
///   call to a server already present in the current lane closes that lane first, so same-server
///   calls always run strictly ordered and never overlap.
/// - Every other side-effecting call (`FileWrite`, terminal, unknown tool) stays a
///   `ToolBatchWave::Serial` barrier that never executes concurrently with any sibling.
/// - Every wave type is a barrier relative to the others: waves run in emitted order.
pub fn plan_tool_batch_waves(descriptors: &[BatchCallDescriptor]) -> Vec<ToolBatchWave> {
    let mut waves = Vec::new();
    let mut pending_parallel: Vec<usize> = Vec::new();
    let mut pending_lane: Vec<usize> = Vec::new();
    let mut lane_plugins: Vec<&str> = Vec::new();

    for d in descriptors {
        let is_read_only = d.loop_blocked || d.mutability == ToolMutability::ReadOnly;
        let lane_plugin = if is_read_only {
            None
        } else {
            d.plugin.as_deref()
        };

        if let Some(plugin) = lane_plugin {
            if !pending_parallel.is_empty() {
                waves.push(ToolBatchWave::Parallel(std::mem::take(
                    &mut pending_parallel,
                )));
            }
            if lane_plugins.contains(&plugin) {
                // This server already has an earlier in-flight-ordered call in the lane: close the
                // lane so the new call runs strictly after it.
                waves.push(ToolBatchWave::PluginLane(std::mem::take(&mut pending_lane)));
                lane_plugins.clear();
            }
            pending_lane.push(d.index);
            lane_plugins.push(plugin);
            continue;
        }

        if !pending_lane.is_empty() {
            waves.push(ToolBatchWave::PluginLane(std::mem::take(&mut pending_lane)));
            lane_plugins.clear();
        }

        if is_read_only {
            pending_parallel.push(d.index);
        } else {
            if !pending_parallel.is_empty() {
                waves.push(ToolBatchWave::Parallel(std::mem::take(
                    &mut pending_parallel,
                )));
            }
            waves.push(ToolBatchWave::Serial(d.index));
        }
    }
    if !pending_parallel.is_empty() {
        waves.push(ToolBatchWave::Parallel(pending_parallel));
    }
    if !pending_lane.is_empty() {
        waves.push(ToolBatchWave::PluginLane(pending_lane));
    }
    waves
}

/// Check if a later call in the same batch depends on or conflicts with an earlier unapproved
/// (`Pending`) side-effecting call and therefore must be deferred instead of racing stale state.
pub fn conflicts_with_pending_approval(
    desc: &BatchCallDescriptor,
    pending_write_paths: &[Option<PathBuf>],
    pending_global: bool,
) -> Option<String> {
    if desc.loop_blocked {
        return None;
    }
    if pending_global && (desc.is_file_read || desc.mutability != ToolMutability::ReadOnly) {
        return Some(
            "deferred: an earlier side-effecting tool call in this batch is waiting for user approval"
                .to_string(),
        );
    }
    if !pending_write_paths.is_empty() && desc.mutability == ToolMutability::GlobalSideEffect {
        return Some(
            "deferred: global side-effect depends on an earlier pending file write approval"
                .to_string(),
        );
    }
    if !pending_write_paths.is_empty()
        && (desc.is_file_read || desc.mutability == ToolMutability::FileWrite)
    {
        for wp in pending_write_paths {
            let overlaps = match (wp.as_deref(), desc.target_path.as_deref()) {
                (Some(a), Some(b)) => paths_overlap(a, b),
                (None, _) => true,
                (Some(_), None) => desc.mutability == ToolMutability::FileWrite,
            };
            if overlaps {
                let path_hint = desc
                    .target_path
                    .as_deref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "target path".to_string());
                return Some(format!(
                    "deferred: depends on an earlier pending write approval touching {path_hint}"
                ));
            }
        }
    }
    None
}

/// Compute the per-call timeout duration for a tool call.
/// Returns `None` for interactive tools (`ask_user`) that wait on human input.
pub fn effective_tool_timeout(
    tool_name: &str,
    args: &Value,
    default_timeout_secs: u64,
) -> Option<Duration> {
    let base = default_timeout_secs.max(1);
    match tool_name {
        "ask_user" => None,
        "terminal" | "exec"
            if args
                .get("wait_for")
                .and_then(|v| v.as_str())
                .is_some_and(|s| !s.trim().is_empty()) =>
        {
            Some(Duration::from_secs(
                crate::bg_tasks::wait_secs(args).saturating_add(5),
            ))
        }
        "terminal" | "exec" => {
            let requested = args
                .get("timeout_secs")
                .and_then(|v| v.as_u64())
                .map(|s| s.clamp(1, modesty_effects::MAX_EXEC_TIMEOUT_SECS))
                .unwrap_or(base);
            // Honor shorter or longer model-chosen timeouts up to MAX_EXEC_TIMEOUT_SECS,
            // giving ExecCommand's internal timeout 5s of grace to kill the process tree cleanly.
            Some(Duration::from_secs(requested.saturating_add(5)))
        }
        "subagent" | "job" => Some(Duration::from_secs(base.max(300))),
        "bg_task" if args.get("action").and_then(|v| v.as_str()) == Some("wait") => Some(
            Duration::from_secs(crate::bg_tasks::wait_secs(args).saturating_add(5)),
        ),
        _ => Some(Duration::from_secs(base)),
    }
}

enum SlotTrack<T> {
    NotRun,
    Running,
    Completed(T),
}

async fn wait_cancelled(rx: &mut watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow() {
            return;
        }
    }
    std::future::pending::<()>().await;
}

/// Run `indices` concurrently (bounded by `sem`), recording each completed value in `slots`.
///
/// Returns `false` when turn cancellation interrupted the group. Completed siblings keep their
/// `Completed` slot, in-flight siblings stay `Running` (reported as `Cancelled`), and siblings
/// that never acquired a permit stay `NotRun`, exactly as the pre-existing parallel wave did.
async fn run_concurrent_group<T, Fut, MakeFut>(
    indices: &[usize],
    sem: &Arc<Semaphore>,
    slots: &Arc<Mutex<Vec<SlotTrack<T>>>>,
    cancel_rx: &mut watch::Receiver<bool>,
    make_future: &mut MakeFut,
) -> bool
where
    MakeFut: FnMut(usize) -> Fut,
    Fut: Future<Output = T>,
{
    let mut futs = Vec::with_capacity(indices.len());
    for &idx in indices {
        let fut = make_future(idx);
        let sem_c = Arc::clone(sem);
        let slots_c = Arc::clone(slots);
        let cancel_check = cancel_rx.clone();
        futs.push(async move {
            let Ok(_permit) = sem_c.acquire_owned().await else {
                return;
            };
            if *cancel_check.borrow() {
                // Never started: leave slot as NotRun.
                return;
            }
            {
                let mut guard = slots_c.lock().await;
                guard[idx] = SlotTrack::Running;
            }
            let res = fut.await;
            let mut guard = slots_c.lock().await;
            guard[idx] = SlotTrack::Completed(res);
        });
    }
    tokio::select! {
        biased;
        _ = wait_cancelled(cancel_rx) => false,
        _ = futures_util::future::join_all(futs) => true,
    }
}

/// Execute planned waves in order with:
/// - configurable concurrency cap (`max_concurrency`) on `ToolBatchWave::Parallel` and
///   `ToolBatchWave::PluginLane` waves,
/// - strict serial execution on `ToolBatchWave::Serial` waves,
/// - deterministic original-call-order output regardless of completion order,
/// - accurate per-call cancellation accounting (`Completed`, `Cancelled`, `NotRun`), and
/// - optional callback `on_serial_result` so callers can observe pending approvals between waves
///   (invoked for `Serial` calls and for each finished `PluginLane` member, in emitted order).
pub async fn execute_waves_cancellable<T, Fut, MakeFut, OnSerial>(
    waves: &[ToolBatchWave],
    total_calls: usize,
    max_concurrency: usize,
    cancel_rx: &mut watch::Receiver<bool>,
    mut make_future: MakeFut,
    mut on_serial_result: OnSerial,
) -> BatchExecutionReport<T>
where
    MakeFut: FnMut(usize) -> Fut,
    Fut: Future<Output = T>,
    OnSerial: FnMut(usize, &T),
{
    let slots: Arc<Mutex<Vec<SlotTrack<T>>>> = Arc::new(Mutex::new(
        (0..total_calls).map(|_| SlotTrack::NotRun).collect(),
    ));
    let sem = Arc::new(Semaphore::new(max_concurrency.max(1)));
    let mut cancelled = false;

    for wave in waves {
        if *cancel_rx.borrow() {
            cancelled = true;
            break;
        }
        match wave {
            ToolBatchWave::Serial(idx) => {
                let idx = *idx;
                {
                    let mut guard = slots.lock().await;
                    guard[idx] = SlotTrack::Running;
                }
                let fut = make_future(idx);
                let completed = tokio::select! {
                    biased;
                    _ = wait_cancelled(cancel_rx) => {
                        cancelled = true;
                        None
                    }
                    res = fut => Some(res),
                };
                if let Some(res) = completed {
                    on_serial_result(idx, &res);
                    let mut guard = slots.lock().await;
                    guard[idx] = SlotTrack::Completed(res);
                } else {
                    break;
                }
            }
            ToolBatchWave::Parallel(indices) => {
                if indices.len() == 1 {
                    let idx = indices[0];
                    {
                        let mut guard = slots.lock().await;
                        guard[idx] = SlotTrack::Running;
                    }
                    let fut = make_future(idx);
                    let completed = tokio::select! {
                        biased;
                        _ = wait_cancelled(cancel_rx) => {
                            cancelled = true;
                            None
                        }
                        res = fut => Some(res),
                    };
                    if let Some(res) = completed {
                        let mut guard = slots.lock().await;
                        guard[idx] = SlotTrack::Completed(res);
                    } else {
                        break;
                    }
                } else {
                    if !run_concurrent_group(indices, &sem, &slots, cancel_rx, &mut make_future)
                        .await
                    {
                        cancelled = true;
                        break;
                    }
                }
            }
            ToolBatchWave::PluginLane(indices) => {
                if !run_concurrent_group(indices, &sem, &slots, cancel_rx, &mut make_future).await {
                    cancelled = true;
                    break;
                }
                // Per-server ordering is guaranteed by the lane split; surface each finished lane
                // member in emitted order so a pending approval still defers every later wave.
                for &idx in indices {
                    let taken = {
                        let mut guard = slots.lock().await;
                        let slot = std::mem::replace(&mut guard[idx], SlotTrack::NotRun);
                        match slot {
                            SlotTrack::Completed(v) => Some(v),
                            other => {
                                guard[idx] = other;
                                None
                            }
                        }
                    };
                    if let Some(res) = taken {
                        on_serial_result(idx, &res);
                        let mut guard = slots.lock().await;
                        guard[idx] = SlotTrack::Completed(res);
                    }
                }
            }
        }
    }

    let mut guard = slots.lock().await;
    let outcomes = guard
        .drain(..)
        .map(|slot| match slot {
            SlotTrack::Completed(v) => CallSlotOutcome::Completed(v),
            SlotTrack::Running => CallSlotOutcome::Cancelled,
            SlotTrack::NotRun => CallSlotOutcome::NotRun,
        })
        .collect();

    BatchExecutionReport {
        outcomes,
        cancelled,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    #[test]
    fn eligibility_and_wave_planning_rules() {
        let docs_ro = PluginCallTarget {
            plugin: "docs".into(),
            read_only: true,
        };
        let stripe_rw = PluginCallTarget {
            plugin: "stripe".into(),
            read_only: false,
        };
        let descs = vec![
            describe_batch_call(0, "/ws", "read_file", &json!({"path": "a.rs"}), None, false),
            describe_batch_call(
                1,
                "/ws",
                "search_files",
                &json!({"pattern": "foo"}),
                None,
                false,
            ),
            describe_batch_call(
                2,
                "/ws",
                "mcp__docs__get_page",
                &json!({"id": "1"}),
                Some(&docs_ro),
                false,
            ),
            describe_batch_call(
                3,
                "/ws",
                "write_file",
                &json!({"path": "a.rs", "content": "x"}),
                None,
                false,
            ),
            describe_batch_call(4, "/ws", "read_file", &json!({"path": "a.rs"}), None, false),
            describe_batch_call(
                5,
                "/ws",
                "mcp__stripe__charge",
                &json!({"amount": 100}),
                Some(&stripe_rw),
                false,
            ),
            describe_batch_call(6, "/ws", "unknown_custom_tool", &json!({}), None, false),
        ];

        assert_eq!(descs[0].mutability, ToolMutability::ReadOnly);
        assert_eq!(descs[1].mutability, ToolMutability::ReadOnly);
        assert_eq!(descs[2].mutability, ToolMutability::ReadOnly);
        assert_eq!(descs[3].mutability, ToolMutability::FileWrite);
        assert_eq!(descs[4].mutability, ToolMutability::ReadOnly);
        // Fail-closed: non-read-only MCP and unknown tools are GlobalSideEffect.
        assert_eq!(descs[5].mutability, ToolMutability::GlobalSideEffect);
        assert_eq!(descs[6].mutability, ToolMutability::GlobalSideEffect);
        // Only resolved MCP calls carry a server name; unknown tools have none.
        assert_eq!(descs[5].plugin.as_deref(), Some("stripe"));
        assert!(descs[6].plugin.is_none());

        let waves = plan_tool_batch_waves(&descs);
        assert_eq!(
            waves,
            vec![
                ToolBatchWave::Parallel(vec![0, 1, 2]),
                ToolBatchWave::Serial(3),
                ToolBatchWave::Parallel(vec![4]),
                ToolBatchWave::PluginLane(vec![5]),
                ToolBatchWave::Serial(6),
            ]
        );
    }

    #[test]
    fn conflict_detection_catches_overlapping_writes_and_dependent_reads() {
        let same_file_writes = vec![
            describe_batch_call(
                0,
                "/ws",
                "write_file",
                &json!({"path": "src/lib.rs"}),
                None,
                false,
            ),
            describe_batch_call(
                1,
                "/ws",
                "edit_file",
                &json!({"path": "./src/lib.rs"}),
                None,
                false,
            ),
        ];
        let conflicts = detect_batch_conflicts(&same_file_writes);
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].call_index, 1);
        assert_eq!(conflicts[0].conflicting_with, 0);

        let write_then_read = vec![
            describe_batch_call(
                0,
                "/ws",
                "write_file",
                &json!({"path": "src/foo.rs"}),
                None,
                false,
            ),
            describe_batch_call(
                1,
                "/ws",
                "read_file",
                &json!({"path": "src/foo.rs"}),
                None,
                false,
            ),
        ];
        let conflicts2 = detect_batch_conflicts(&write_then_read);
        assert_eq!(conflicts2.len(), 1);
        assert!(conflicts2[0].reason.contains("depends on earlier write"));

        // Writes are still always serialized even for disjoint paths.
        let disjoint_writes = vec![
            describe_batch_call(
                0,
                "/ws",
                "write_file",
                &json!({"path": "a.rs"}),
                None,
                false,
            ),
            describe_batch_call(
                1,
                "/ws",
                "write_file",
                &json!({"path": "b.rs"}),
                None,
                false,
            ),
        ];
        assert_eq!(
            plan_tool_batch_waves(&disjoint_writes),
            vec![ToolBatchWave::Serial(0), ToolBatchWave::Serial(1)]
        );
    }

    #[tokio::test]
    async fn parallel_wave_enforces_cap_and_preserves_call_order_under_out_of_order_completion() {
        let waves = vec![ToolBatchWave::Parallel(vec![0, 1, 2, 3])];
        let (_tx, mut cancel_rx) = watch::channel(false);
        let in_flight = Arc::new(AtomicUsize::new(0));
        let max_seen = Arc::new(AtomicUsize::new(0));
        // Deliberately inverted latencies: call 0 is slowest, call 2 is fastest.
        let delays_ms = [90u64, 50, 10, 60];

        let t0 = Instant::now();
        let report = execute_waves_cancellable(
            &waves,
            4,
            2, // concurrency cap = 2
            &mut cancel_rx,
            |idx| {
                let inf = Arc::clone(&in_flight);
                let mx = Arc::clone(&max_seen);
                let d = delays_ms[idx];
                async move {
                    let cur = inf.fetch_add(1, Ordering::SeqCst) + 1;
                    mx.fetch_max(cur, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(d)).await;
                    inf.fetch_sub(1, Ordering::SeqCst);
                    format!("result-{idx}")
                }
            },
            |_, _| {},
        )
        .await;
        let elapsed = t0.elapsed();

        assert!(!report.cancelled);
        assert_eq!(
            max_seen.load(Ordering::SeqCst),
            2,
            "must run concurrently up to cap=2"
        );
        assert!(
            elapsed < Duration::from_millis(190),
            "parallel execution ({elapsed:?}) should beat sequential sum (210ms)"
        );

        let vals: Vec<String> = report
            .outcomes
            .into_iter()
            .map(|o| match o {
                CallSlotOutcome::Completed(v) => v,
                other => panic!("expected Completed, got {other:?}"),
            })
            .collect();
        assert_eq!(vals, vec!["result-0", "result-1", "result-2", "result-3"]);
    }

    #[tokio::test]
    async fn mid_batch_cancellation_records_completed_cancelled_and_not_run() {
        // Wave 1 has 3 parallel calls with concurrency cap = 2:
        // - slot 0 finishes fast (5ms)
        // - slot 1 hangs until cancelled
        // - slot 2 waits for slot 0's permit, starts, and hangs until cancelled
        // Wave 2 has serial slot 3 which never runs.
        let waves = vec![
            ToolBatchWave::Parallel(vec![0, 1, 2]),
            ToolBatchWave::Serial(3),
        ];
        let (cancel_tx, mut cancel_rx) = watch::channel(false);
        let started_count = Arc::new(AtomicUsize::new(0));

        let tx_clone = cancel_tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(45)).await;
            let _ = tx_clone.send(true);
        });

        let report = execute_waves_cancellable(
            &waves,
            4,
            2,
            &mut cancel_rx,
            |idx| {
                let sc = Arc::clone(&started_count);
                async move {
                    sc.fetch_add(1, Ordering::SeqCst);
                    if idx == 0 {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                        format!("done-{idx}")
                    } else {
                        tokio::time::sleep(Duration::from_secs(5)).await;
                        format!("done-{idx}")
                    }
                }
            },
            |_, _| {},
        )
        .await;

        assert!(report.cancelled);
        assert_eq!(report.outcomes.len(), 4);
        assert!(matches!(
            &report.outcomes[0],
            CallSlotOutcome::Completed(v) if v == "done-0"
        ));
        assert!(matches!(&report.outcomes[1], CallSlotOutcome::Cancelled));
        assert!(matches!(&report.outcomes[2], CallSlotOutcome::Cancelled));
        assert!(matches!(&report.outcomes[3], CallSlotOutcome::NotRun));
    }

    #[test]
    fn pending_file_write_defers_later_global_side_effect_in_same_batch() {
        let root = std::env::temp_dir().join("modesty-mod76-pending-global");
        let root_str = root.to_string_lossy();
        let calls = [
            (
                "write_file",
                json!({"path": "src/lib.rs", "content": "pub fn x() {}"}),
            ),
            ("terminal", json!({"command": "cargo test"})),
            (
                "apply_verified_diff",
                json!({"path": "src/lib.rs", "diff": "..."}),
            ),
            ("read_file", json!({"path": "README.md"})),
        ];
        let descs: Vec<_> = calls
            .iter()
            .enumerate()
            .map(|(i, (name, args))| describe_batch_call(i, &root_str, name, args, None, false))
            .collect();
        let pending_paths = vec![descs[0].target_path.clone()];

        // Global side-effects (`terminal`, `apply_verified_diff`) MUST be deferred when an earlier
        // FileWrite is awaiting user approval.
        assert!(
            conflicts_with_pending_approval(&descs[1], &pending_paths, false).is_some(),
            "terminal must be deferred after pending write_file"
        );
        assert!(
            conflicts_with_pending_approval(&descs[2], &pending_paths, false).is_some(),
            "apply_verified_diff must be deferred after pending write_file"
        );
        // Unrelated read of README.md is still allowed.
        assert!(
            conflicts_with_pending_approval(&descs[3], &pending_paths, false).is_none(),
            "disjoint read_file should not be deferred"
        );
    }

    fn mcp_call(index: usize, server: &PluginCallTarget) -> BatchCallDescriptor {
        describe_batch_call(
            index,
            "/ws",
            &format!("mcp__{}__write", server.plugin),
            &json!({"call": index}),
            Some(server),
            false,
        )
    }

    #[test]
    fn mcp_plugin_calls_lane_per_server_instead_of_one_global_queue() {
        let alpha = PluginCallTarget {
            plugin: "alpha".into(),
            read_only: false,
        };
        let beta = PluginCallTarget {
            plugin: "beta".into(),
            read_only: false,
        };

        // Two separate servers in one batch share a lane: no cross-server queue.
        let cross_server = vec![mcp_call(0, &alpha), mcp_call(1, &beta)];
        assert_eq!(
            plan_tool_batch_waves(&cross_server),
            vec![ToolBatchWave::PluginLane(vec![0, 1])]
        );

        // Repeated calls to the same server never share a lane: per-server ordering holds.
        let same_server = vec![mcp_call(0, &alpha), mcp_call(1, &alpha)];
        assert_eq!(
            plan_tool_batch_waves(&same_server),
            vec![
                ToolBatchWave::PluginLane(vec![0]),
                ToolBatchWave::PluginLane(vec![1]),
            ]
        );

        // alpha, beta, alpha must not let the second alpha overtake the first.
        let interleaved = vec![mcp_call(0, &alpha), mcp_call(1, &beta), mcp_call(2, &alpha)];
        assert_eq!(
            plan_tool_batch_waves(&interleaved),
            vec![
                ToolBatchWave::PluginLane(vec![0, 1]),
                ToolBatchWave::PluginLane(vec![2]),
            ]
        );

        // Lanes remain barriers: local writes, terminal calls, and reads keep emitted order.
        let mixed = vec![
            mcp_call(0, &alpha),
            describe_batch_call(
                1,
                "/ws",
                "write_file",
                &json!({"path": "a.rs", "content": "x"}),
                None,
                false,
            ),
            mcp_call(2, &beta),
            describe_batch_call(3, "/ws", "read_file", &json!({"path": "a.rs"}), None, false),
            describe_batch_call(
                4,
                "/ws",
                "terminal",
                &json!({"command": "cargo test"}),
                None,
                false,
            ),
            mcp_call(5, &alpha),
        ];
        assert_eq!(
            plan_tool_batch_waves(&mixed),
            vec![
                ToolBatchWave::PluginLane(vec![0]),
                ToolBatchWave::Serial(1),
                ToolBatchWave::PluginLane(vec![2]),
                ToolBatchWave::Parallel(vec![3]),
                ToolBatchWave::Serial(4),
                ToolBatchWave::PluginLane(vec![5]),
            ]
        );
    }

    #[test]
    fn unresolved_mcp_plugin_call_stays_fail_closed_serial() {
        let ghost = describe_batch_call(0, "/ws", "mcp__ghost__write", &json!({}), None, false);
        assert!(ghost.plugin.is_none());
        assert_eq!(ghost.mutability, ToolMutability::GlobalSideEffect);
        assert_eq!(
            plan_tool_batch_waves(std::slice::from_ref(&ghost)),
            vec![ToolBatchWave::Serial(0)]
        );
    }

    #[test]
    fn conflict_detection_skips_independent_plugin_servers_only() {
        let alpha = PluginCallTarget {
            plugin: "alpha".into(),
            read_only: false,
        };
        let beta = PluginCallTarget {
            plugin: "beta".into(),
            read_only: false,
        };

        assert!(
            detect_batch_conflicts(&[mcp_call(0, &alpha), mcp_call(1, &beta)]).is_empty(),
            "two different MCP servers are independent"
        );

        let same = detect_batch_conflicts(&[mcp_call(0, &alpha), mcp_call(1, &alpha)]);
        assert_eq!(same.len(), 1);
        assert_eq!(same[0].call_index, 1);
        assert_eq!(same[0].conflicting_with, 0);

        // A plugin call still conflicts with an earlier local write.
        let after_write = detect_batch_conflicts(&[
            describe_batch_call(
                0,
                "/ws",
                "write_file",
                &json!({"path": "a.rs"}),
                None,
                false,
            ),
            mcp_call(1, &beta),
        ]);
        assert_eq!(after_write.len(), 1);
    }

    #[tokio::test]
    async fn distinct_servers_in_one_lane_progress_independently() {
        let waves = vec![ToolBatchWave::PluginLane(vec![0, 1, 2])];
        let (_tx, mut cancel_rx) = watch::channel(false);
        let in_flight = Arc::new(AtomicUsize::new(0));
        let max_seen = Arc::new(AtomicUsize::new(0));
        // Equal latencies: a serialized queue would need 450ms, a lane needs ~150ms.
        let delays_ms = [150u64, 150, 150];

        let t0 = Instant::now();
        let report = execute_waves_cancellable(
            &waves,
            3,
            4,
            &mut cancel_rx,
            |idx| {
                let inf = Arc::clone(&in_flight);
                let mx = Arc::clone(&max_seen);
                let d = delays_ms[idx];
                async move {
                    let cur = inf.fetch_add(1, Ordering::SeqCst) + 1;
                    mx.fetch_max(cur, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(d)).await;
                    inf.fetch_sub(1, Ordering::SeqCst);
                    format!("server-{idx}")
                }
            },
            |_, _| {},
        )
        .await;
        let elapsed = t0.elapsed();

        assert!(!report.cancelled);
        assert_eq!(
            max_seen.load(Ordering::SeqCst),
            3,
            "calls to distinct servers must be in flight together"
        );
        assert!(
            elapsed < Duration::from_millis(400),
            "lane ({elapsed:?}) should beat a serialized 450ms queue"
        );
        let vals: Vec<String> = report
            .outcomes
            .into_iter()
            .map(|o| match o {
                CallSlotOutcome::Completed(v) => v,
                other => panic!("expected Completed, got {other:?}"),
            })
            .collect();
        assert_eq!(vals, vec!["server-0", "server-1", "server-2"]);
    }

    #[tokio::test]
    async fn same_server_calls_stay_strictly_ordered_and_never_overlap() {
        let alpha = PluginCallTarget {
            plugin: "alpha".into(),
            read_only: false,
        };
        let descs = vec![mcp_call(0, &alpha), mcp_call(1, &alpha)];
        let waves = plan_tool_batch_waves(&descs);

        let (_tx, mut cancel_rx) = watch::channel(false);
        let started = Arc::new(Mutex::new(Vec::<usize>::new()));
        let in_flight = Arc::new(AtomicUsize::new(0));
        let max_seen = Arc::new(AtomicUsize::new(0));

        let t0 = Instant::now();
        let report = execute_waves_cancellable(
            &waves,
            2,
            4,
            &mut cancel_rx,
            |idx| {
                let started_c = Arc::clone(&started);
                let inf = Arc::clone(&in_flight);
                let mx = Arc::clone(&max_seen);
                async move {
                    let cur = inf.fetch_add(1, Ordering::SeqCst) + 1;
                    mx.fetch_max(cur, Ordering::SeqCst);
                    started_c.lock().await.push(idx);
                    tokio::time::sleep(Duration::from_millis(80)).await;
                    inf.fetch_sub(1, Ordering::SeqCst);
                    format!("alpha-{idx}")
                }
            },
            |_, _| {},
        )
        .await;
        let elapsed = t0.elapsed();

        assert!(!report.cancelled);
        assert_eq!(
            max_seen.load(Ordering::SeqCst),
            1,
            "one server must never have two calls in flight"
        );
        assert!(
            elapsed >= Duration::from_millis(155),
            "same-server calls must serialize ({elapsed:?})"
        );
        assert_eq!(*started.lock().await, vec![0usize, 1]);
    }

    #[tokio::test]
    async fn lane_member_timeout_does_not_block_or_cancel_its_sibling() {
        let waves = vec![ToolBatchWave::PluginLane(vec![0, 1])];
        let (_tx, mut cancel_rx) = watch::channel(false);

        let report = execute_waves_cancellable(
            &waves,
            2,
            4,
            &mut cancel_rx,
            |idx| async move {
                if idx == 0 {
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    "slow-server-ok".to_string()
                } else {
                    // Per-call timeout is applied by the caller, exactly as in turn_loop.
                    "Error: tool call timed out after 1s".to_string()
                }
            },
            |_, _| {},
        )
        .await;

        assert!(
            !report.cancelled,
            "a single timeout must not cancel the batch"
        );
        assert!(matches!(
            &report.outcomes[0],
            CallSlotOutcome::Completed(v) if v == "slow-server-ok"
        ));
        assert!(matches!(
            &report.outcomes[1],
            CallSlotOutcome::Completed(v) if v.starts_with("Error: tool call timed out")
        ));
    }

    #[tokio::test]
    async fn plugin_lane_cancellation_records_completed_and_cancelled() {
        let waves = vec![ToolBatchWave::PluginLane(vec![0, 1, 2])];
        let (cancel_tx, mut cancel_rx) = watch::channel(false);
        let tx_clone = cancel_tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(40)).await;
            let _ = tx_clone.send(true);
        });

        let report = execute_waves_cancellable(
            &waves,
            3,
            2,
            &mut cancel_rx,
            |idx| async move {
                if idx == 0 {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    format!("done-{idx}")
                } else {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    format!("done-{idx}")
                }
            },
            |_, _| {},
        )
        .await;

        assert!(report.cancelled);
        assert!(matches!(
            &report.outcomes[0],
            CallSlotOutcome::Completed(v) if v == "done-0"
        ));
        assert!(matches!(&report.outcomes[1], CallSlotOutcome::Cancelled));
        assert!(matches!(&report.outcomes[2], CallSlotOutcome::Cancelled));
    }

    #[tokio::test]
    async fn plugin_lane_reports_pending_approvals_in_emitted_order() {
        let waves = vec![
            ToolBatchWave::PluginLane(vec![0, 1]),
            ToolBatchWave::Serial(2),
        ];
        let (_tx, mut cancel_rx) = watch::channel(false);
        let seen = Arc::new(std::sync::Mutex::new(Vec::<usize>::new()));

        let seen_c = Arc::clone(&seen);
        let report = execute_waves_cancellable(
            &waves,
            3,
            4,
            &mut cancel_rx,
            |idx| async move {
                if idx == 0 {
                    tokio::time::sleep(Duration::from_millis(40)).await;
                }
                format!("res-{idx}")
            },
            move |idx, _| {
                seen_c.lock().unwrap_or_else(|e| e.into_inner()).push(idx);
            },
        )
        .await;

        assert!(!report.cancelled);
        assert_eq!(
            *seen.lock().unwrap_or_else(|e| e.into_inner()),
            vec![0usize, 1, 2]
        );
    }
}
