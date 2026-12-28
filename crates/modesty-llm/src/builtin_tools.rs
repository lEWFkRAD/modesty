//! Single source of truth for Modesty's built-in tool registry.
//!
//! Every built-in tool name — advertised schemas, fast in-process memory dispatch,
//! minimal-mode filtering, subagent filtering, and parallel mutability classification —
//! is described here once. Adding a tool to this enum forces every consumer to classify
//! it explicitly (no separate string allowlists can drift out of sync).

/// Coarse base mutability for a built-in tool, before action-dependent inspection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BuiltinBaseMutability {
    /// Strictly read-only, side-effect-free call eligible for concurrent execution.
    ReadOnly,
    /// Targets a specific file or directory for mutation (`write_file`, `edit_file`).
    FileWrite,
    /// Arbitrary or global side effect, never parallelized.
    GlobalSideEffect,
    /// Mutability depends on the `action` argument (see [`crate::builtin_tools`] consumers).
    ActionDependent,
}

/// A single built-in tool's static metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuiltinToolMeta {
    pub tool: BuiltinTool,
    pub name: &'static str,
    /// Advertised in `ModestyRuntime::builtin_tool_specs_ref()`.
    pub in_builtin_catalog: bool,
    /// Handled directly by `ModestyRuntime::try_execute_memory_tool`.
    pub fast_memory_dispatch: bool,
    /// Part of `ModestyRuntime::CORE_TURN_TOOL_NAMES`.
    pub core_turn: bool,
    /// Part of `ModestyRuntime::EXTENDED_BUILTIN_TOOL_NAMES`.
    pub extended_builtin: bool,
    /// Kept when `is_minimal_mode_allowed_tool` filters the minimal harness surface.
    pub minimal_mode_allowed: bool,
    /// Kept for read-only subagents.
    pub subagent_read_only: bool,
    /// Kept for read/write subagents.
    pub subagent_read_write: bool,
    pub base_mutability: BuiltinBaseMutability,
}

macro_rules! define_builtin_tools {
    ($(
        $variant:ident => $name:literal {
            in_builtin_catalog: $in_catalog:expr,
            fast_memory_dispatch: $fast:expr,
            core_turn: $core:expr,
            extended_builtin: $extended:expr,
            minimal_mode_allowed: $minimal:expr,
            subagent_read_only: $sub_ro:expr,
            subagent_read_write: $sub_rw:expr,
            base_mutability: $mutability:expr,
        }
    )+) => {
        /// Every built-in tool recognized by the harness.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum BuiltinTool {
            $($variant,)+
        }

        /// All built-in tools, in enum-discriminant order.
        pub const ALL_BUILTIN_TOOLS: &[BuiltinTool] = &[
            $(BuiltinTool::$variant,)+
        ];

        static ALL_BUILTIN_TOOL_META: &[BuiltinToolMeta] = &[
            $(
                BuiltinToolMeta {
                    tool: BuiltinTool::$variant,
                    name: $name,
                    in_builtin_catalog: $in_catalog,
                    fast_memory_dispatch: $fast,
                    core_turn: $core,
                    extended_builtin: $extended,
                    minimal_mode_allowed: $minimal,
                    subagent_read_only: $sub_ro,
                    subagent_read_write: $sub_rw,
                    base_mutability: $mutability,
                },
            )+
        ];

        impl BuiltinTool {
            /// Resolve a wire tool name to its built-in registry entry.
            pub fn from_name(name: &str) -> Option<Self> {
                match name {
                    $( $name => Some(BuiltinTool::$variant), )+
                    _ => None,
                }
            }

            /// Static metadata for this tool.
            pub fn meta(self) -> &'static BuiltinToolMeta {
                &ALL_BUILTIN_TOOL_META[self as usize]
            }

            /// Canonical wire name for this tool.
            pub fn name(self) -> &'static str {
                self.meta().name
            }
        }
    };
}

define_builtin_tools! {
    ApplyVerifiedDiff => "apply_verified_diff" {
        in_builtin_catalog: true, fast_memory_dispatch: false, core_turn: false,
        extended_builtin: true, minimal_mode_allowed: false,
        subagent_read_only: false, subagent_read_write: true,
        base_mutability: BuiltinBaseMutability::GlobalSideEffect,
    }
    WriteFile => "write_file" {
        in_builtin_catalog: true, fast_memory_dispatch: false, core_turn: true,
        extended_builtin: false, minimal_mode_allowed: true,
        subagent_read_only: false, subagent_read_write: true,
        base_mutability: BuiltinBaseMutability::FileWrite,
    }
    EditFile => "edit_file" {
        in_builtin_catalog: true, fast_memory_dispatch: false, core_turn: true,
        extended_builtin: false, minimal_mode_allowed: true,
        subagent_read_only: false, subagent_read_write: true,
        base_mutability: BuiltinBaseMutability::FileWrite,
    }
    ReadFile => "read_file" {
        in_builtin_catalog: true, fast_memory_dispatch: true, core_turn: true,
        extended_builtin: false, minimal_mode_allowed: false,
        subagent_read_only: true, subagent_read_write: true,
        base_mutability: BuiltinBaseMutability::ReadOnly,
    }
    // Not advertised on purpose. An engine that shows pictures by itself offers this name to the
    // model, and leaves it to us as soon as we offer it too. But it hands over every reply that
    // also calls one of our tools (`view_image` + `terminal`), and those calls land here.
    ViewImage => "view_image" {
        in_builtin_catalog: false, fast_memory_dispatch: true, core_turn: false,
        extended_builtin: false, minimal_mode_allowed: true,
        subagent_read_only: true, subagent_read_write: true,
        base_mutability: BuiltinBaseMutability::ReadOnly,
    }
    SearchFiles => "search_files" {
        in_builtin_catalog: true, fast_memory_dispatch: true, core_turn: true,
        extended_builtin: false, minimal_mode_allowed: false,
        subagent_read_only: true, subagent_read_write: true,
        base_mutability: BuiltinBaseMutability::ReadOnly,
    }
    Terminal => "terminal" {
        in_builtin_catalog: true, fast_memory_dispatch: false, core_turn: true,
        extended_builtin: false, minimal_mode_allowed: true,
        subagent_read_only: false, subagent_read_write: true,
        base_mutability: BuiltinBaseMutability::GlobalSideEffect,
    }
    SysProbe => "sys_probe" {
        in_builtin_catalog: true, fast_memory_dispatch: false, core_turn: false,
        extended_builtin: false, minimal_mode_allowed: true,
        subagent_read_only: true, subagent_read_write: true,
        base_mutability: BuiltinBaseMutability::ReadOnly,
    }
    SelfRebuild => "self_rebuild" {
        in_builtin_catalog: true, fast_memory_dispatch: false, core_turn: false,
        extended_builtin: true, minimal_mode_allowed: true,
        subagent_read_only: false, subagent_read_write: false,
        base_mutability: BuiltinBaseMutability::GlobalSideEffect,
    }
    FileAttach => "file_attach" {
        in_builtin_catalog: true, fast_memory_dispatch: false, core_turn: true,
        extended_builtin: false, minimal_mode_allowed: true,
        subagent_read_only: false, subagent_read_write: false,
        base_mutability: BuiltinBaseMutability::GlobalSideEffect,
    }
    WebSearch => "web_search" {
        in_builtin_catalog: true, fast_memory_dispatch: false, core_turn: true,
        extended_builtin: false, minimal_mode_allowed: true,
        subagent_read_only: true, subagent_read_write: true,
        base_mutability: BuiltinBaseMutability::ReadOnly,
    }
    WebFetch => "web_fetch" {
        in_builtin_catalog: true, fast_memory_dispatch: false, core_turn: true,
        extended_builtin: false, minimal_mode_allowed: true,
        subagent_read_only: true, subagent_read_write: true,
        base_mutability: BuiltinBaseMutability::ReadOnly,
    }
    PlanSet => "plan_set" {
        in_builtin_catalog: true, fast_memory_dispatch: true, core_turn: false,
        extended_builtin: false, minimal_mode_allowed: true,
        subagent_read_only: false, subagent_read_write: false,
        base_mutability: BuiltinBaseMutability::GlobalSideEffect,
    }
    PlanStep => "plan_step" {
        in_builtin_catalog: true, fast_memory_dispatch: true, core_turn: false,
        extended_builtin: false, minimal_mode_allowed: true,
        subagent_read_only: false, subagent_read_write: false,
        base_mutability: BuiltinBaseMutability::GlobalSideEffect,
    }
    GoalUpdate => "goal_update" {
        in_builtin_catalog: true, fast_memory_dispatch: true, core_turn: false,
        extended_builtin: false, minimal_mode_allowed: true,
        subagent_read_only: false, subagent_read_write: false,
        base_mutability: BuiltinBaseMutability::GlobalSideEffect,
    }
    LoopTrack => "loop_track" {
        in_builtin_catalog: true, fast_memory_dispatch: true, core_turn: false,
        extended_builtin: true, minimal_mode_allowed: false,
        subagent_read_only: false, subagent_read_write: false,
        base_mutability: BuiltinBaseMutability::GlobalSideEffect,
    }
    SessionStats => "session_stats" {
        in_builtin_catalog: true, fast_memory_dispatch: true, core_turn: false,
        extended_builtin: true, minimal_mode_allowed: false,
        subagent_read_only: false, subagent_read_write: false,
        base_mutability: BuiltinBaseMutability::ReadOnly,
    }
    BodyState => "body_state" {
        in_builtin_catalog: true, fast_memory_dispatch: true, core_turn: false,
        extended_builtin: true, minimal_mode_allowed: true,
        subagent_read_only: false, subagent_read_write: false,
        base_mutability: BuiltinBaseMutability::ReadOnly,
    }
    SearchSession => "search_session" {
        in_builtin_catalog: true, fast_memory_dispatch: true, core_turn: false,
        extended_builtin: true, minimal_mode_allowed: true,
        subagent_read_only: false, subagent_read_write: false,
        base_mutability: BuiltinBaseMutability::ReadOnly,
    }
    ReadSession => "read_session" {
        in_builtin_catalog: true, fast_memory_dispatch: true, core_turn: false,
        extended_builtin: true, minimal_mode_allowed: true,
        subagent_read_only: false, subagent_read_write: false,
        base_mutability: BuiltinBaseMutability::ReadOnly,
    }
    OtherWork => "other_work" {
        in_builtin_catalog: true, fast_memory_dispatch: true, core_turn: false,
        extended_builtin: true, minimal_mode_allowed: true,
        subagent_read_only: false, subagent_read_write: false,
        base_mutability: BuiltinBaseMutability::ReadOnly,
    }
    Project => "project" {
        in_builtin_catalog: true, fast_memory_dispatch: true, core_turn: false,
        extended_builtin: true, minimal_mode_allowed: true,
        subagent_read_only: false, subagent_read_write: false,
        base_mutability: BuiltinBaseMutability::ActionDependent,
    }
    ProjectNote => "project_note" {
        in_builtin_catalog: false, fast_memory_dispatch: false, core_turn: false,
        extended_builtin: false, minimal_mode_allowed: true,
        subagent_read_only: true, subagent_read_write: true,
        base_mutability: BuiltinBaseMutability::ReadOnly,
    }
    MemoryUpdate => "memory_update" {
        in_builtin_catalog: true, fast_memory_dispatch: true, core_turn: true,
        extended_builtin: false, minimal_mode_allowed: true,
        subagent_read_only: false, subagent_read_write: false,
        base_mutability: BuiltinBaseMutability::GlobalSideEffect,
    }
    HindsightRecall => "hindsight_recall" {
        in_builtin_catalog: true, fast_memory_dispatch: true, core_turn: true,
        extended_builtin: false, minimal_mode_allowed: true,
        subagent_read_only: true, subagent_read_write: true,
        base_mutability: BuiltinBaseMutability::ReadOnly,
    }
    HindsightRetain => "hindsight_retain" {
        in_builtin_catalog: true, fast_memory_dispatch: true, core_turn: false,
        extended_builtin: true, minimal_mode_allowed: true,
        subagent_read_only: false, subagent_read_write: false,
        base_mutability: BuiltinBaseMutability::GlobalSideEffect,
    }
    HindsightReflect => "hindsight_reflect" {
        in_builtin_catalog: true, fast_memory_dispatch: true, core_turn: false,
        extended_builtin: true, minimal_mode_allowed: true,
        subagent_read_only: true, subagent_read_write: true,
        base_mutability: BuiltinBaseMutability::GlobalSideEffect,
    }
    HindsightThoughts => "hindsight_thoughts" {
        in_builtin_catalog: true, fast_memory_dispatch: true, core_turn: false,
        extended_builtin: true, minimal_mode_allowed: true,
        subagent_read_only: true, subagent_read_write: true,
        base_mutability: BuiltinBaseMutability::ReadOnly,
    }
    Subagent => "subagent" {
        in_builtin_catalog: true, fast_memory_dispatch: false, core_turn: false,
        extended_builtin: true, minimal_mode_allowed: true,
        subagent_read_only: false, subagent_read_write: false,
        base_mutability: BuiltinBaseMutability::ActionDependent,
    }
    BgTask => "bg_task" {
        in_builtin_catalog: true, fast_memory_dispatch: false, core_turn: false,
        extended_builtin: true, minimal_mode_allowed: true,
        subagent_read_only: false, subagent_read_write: false,
        base_mutability: BuiltinBaseMutability::ActionDependent,
    }
    Job => "job" {
        in_builtin_catalog: true, fast_memory_dispatch: false, core_turn: false,
        extended_builtin: true, minimal_mode_allowed: true,
        subagent_read_only: false, subagent_read_write: false,
        base_mutability: BuiltinBaseMutability::ActionDependent,
    }
    LoadSkill => "load_skill" {
        in_builtin_catalog: true, fast_memory_dispatch: true, core_turn: true,
        extended_builtin: false, minimal_mode_allowed: true,
        subagent_read_only: true, subagent_read_write: true,
        base_mutability: BuiltinBaseMutability::ReadOnly,
    }
    AskUser => "ask_user" {
        in_builtin_catalog: true, fast_memory_dispatch: true, core_turn: true,
        extended_builtin: false, minimal_mode_allowed: true,
        subagent_read_only: false, subagent_read_write: false,
        base_mutability: BuiltinBaseMutability::GlobalSideEffect,
    }
    McpPlugin => "mcp_plugin" {
        in_builtin_catalog: true, fast_memory_dispatch: true, core_turn: false,
        extended_builtin: false, minimal_mode_allowed: true,
        subagent_read_only: false, subagent_read_write: true,
        base_mutability: BuiltinBaseMutability::GlobalSideEffect,
    }
    PeerList => "peer_list" {
        in_builtin_catalog: true, fast_memory_dispatch: false, core_turn: false,
        extended_builtin: true, minimal_mode_allowed: true,
        subagent_read_only: false, subagent_read_write: false,
        base_mutability: BuiltinBaseMutability::ReadOnly,
    }
    PeerMessage => "peer_message" {
        in_builtin_catalog: true, fast_memory_dispatch: false, core_turn: false,
        extended_builtin: true, minimal_mode_allowed: true,
        subagent_read_only: false, subagent_read_write: false,
        base_mutability: BuiltinBaseMutability::GlobalSideEffect,
    }
    TailscaleSite => "tailscale_site" {
        in_builtin_catalog: true, fast_memory_dispatch: false, core_turn: false,
        extended_builtin: true, minimal_mode_allowed: false,
        subagent_read_only: false, subagent_read_write: false,
        base_mutability: BuiltinBaseMutability::ActionDependent,
    }
    ListDir => "list_dir" {
        in_builtin_catalog: false, fast_memory_dispatch: true, core_turn: false,
        extended_builtin: false, minimal_mode_allowed: false,
        subagent_read_only: true, subagent_read_write: true,
        base_mutability: BuiltinBaseMutability::ReadOnly,
    }
    DescribeTool => "describe_tool" {
        in_builtin_catalog: false, fast_memory_dispatch: true, core_turn: false,
        extended_builtin: false, minimal_mode_allowed: true,
        subagent_read_only: false, subagent_read_write: false,
        base_mutability: BuiltinBaseMutability::ReadOnly,
    }
    Memory => "memory" {
        in_builtin_catalog: false, fast_memory_dispatch: false, core_turn: false,
        extended_builtin: false, minimal_mode_allowed: false,
        subagent_read_only: false, subagent_read_write: false,
        base_mutability: BuiltinBaseMutability::ActionDependent,
    }
    WebSearchEx => "web_search_ex" {
        in_builtin_catalog: false, fast_memory_dispatch: false, core_turn: false,
        extended_builtin: false, minimal_mode_allowed: false,
        subagent_read_only: false, subagent_read_write: false,
        base_mutability: BuiltinBaseMutability::ReadOnly,
    }
    SkillsList => "skills_list" {
        in_builtin_catalog: false, fast_memory_dispatch: false, core_turn: false,
        extended_builtin: false, minimal_mode_allowed: false,
        subagent_read_only: false, subagent_read_write: false,
        base_mutability: BuiltinBaseMutability::ReadOnly,
    }
    SkillView => "skill_view" {
        in_builtin_catalog: false, fast_memory_dispatch: false, core_turn: false,
        extended_builtin: false, minimal_mode_allowed: false,
        subagent_read_only: false, subagent_read_write: false,
        base_mutability: BuiltinBaseMutability::ReadOnly,
    }
    CtxGrep => "ctx_grep" {
        in_builtin_catalog: false, fast_memory_dispatch: false, core_turn: false,
        extended_builtin: false, minimal_mode_allowed: false,
        subagent_read_only: false, subagent_read_write: false,
        base_mutability: BuiltinBaseMutability::ReadOnly,
    }
    CtxLines => "ctx_lines" {
        in_builtin_catalog: false, fast_memory_dispatch: false, core_turn: false,
        extended_builtin: false, minimal_mode_allowed: false,
        subagent_read_only: false, subagent_read_write: false,
        base_mutability: BuiltinBaseMutability::ReadOnly,
    }
    CtxInfo => "ctx_info" {
        in_builtin_catalog: false, fast_memory_dispatch: false, core_turn: false,
        extended_builtin: false, minimal_mode_allowed: false,
        subagent_read_only: false, subagent_read_write: false,
        base_mutability: BuiltinBaseMutability::ReadOnly,
    }
    Plan => "plan" {
        in_builtin_catalog: false, fast_memory_dispatch: false, core_turn: false,
        extended_builtin: false, minimal_mode_allowed: false,
        subagent_read_only: false, subagent_read_write: false,
        base_mutability: BuiltinBaseMutability::ActionDependent,
    }
    Todo => "todo" {
        in_builtin_catalog: false, fast_memory_dispatch: false, core_turn: false,
        extended_builtin: false, minimal_mode_allowed: false,
        subagent_read_only: false, subagent_read_write: false,
        base_mutability: BuiltinBaseMutability::ActionDependent,
    }
    TodoList => "todo_list" {
        in_builtin_catalog: false, fast_memory_dispatch: false, core_turn: false,
        extended_builtin: false, minimal_mode_allowed: false,
        subagent_read_only: false, subagent_read_write: false,
        base_mutability: BuiltinBaseMutability::ActionDependent,
    }
}
