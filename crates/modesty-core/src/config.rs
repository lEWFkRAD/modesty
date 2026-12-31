use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::parallel_tools;
use crate::senses::{ChronoceptionConfig, ProprioceptionConfig};
use modesty_effects::{EffectDecision, EffectPolicy, SearchApiKeys};
use modesty_secrets::SecretVault;

use crate::personas::persona_by_name;

// ---------------------------------------------------------------------------
// Config
// ---------------------------------------------------------------------------

pub(crate) const DEFAULT_BASE_URL: &str = "http://127.0.0.1:8010/v1";

/// True for the default address, also when it was written with a slash at the end.
pub(crate) fn is_default_base_url(url: &str) -> bool {
    url.trim().trim_end_matches('/') == DEFAULT_BASE_URL
}

/// The model name that settings got up to 1.0.1 when nobody had chosen one.
const FORMERLY_ASSUMED_MODEL: &str = "qwen4-35b-a3b";
pub(crate) const DEFAULT_TIR_MODE: &str = "kernel_merge";
pub(crate) const DEFAULT_DATA_DIR: &str = "~/.modesty";
pub const ENV_MODESTY_DATA_DIR: &str = "MODESTY_DATA_DIR";
pub(crate) const DEFAULT_BIND_ADDR: &str = "127.0.0.1:8790";
pub(crate) const DEFAULT_HINDSIGHT_URL: &str = "";
pub(crate) const DEFAULT_HINDSIGHT_BANK: &str = "hermes";
pub(crate) const DEFAULT_MAX_TOOL_ROUNDS: usize = 80;
pub(crate) const DEFAULT_MAX_TOKENS: u32 = 16384;
pub(crate) const DEFAULT_REASONING_BUDGET_TOKENS: u32 = 12288;
pub const DEFAULT_RELAY_URL: &str = "https://relay.onyxisystems.com";
pub const DEFAULT_RECOMMENDATIONS_URL: &str =
    "https://raw.githubusercontent.com/lEWFkRAD/modesty/main/data/model-recommendations.v2.json";

fn default_hindsight_url() -> String {
    DEFAULT_HINDSIGHT_URL.to_string()
}

pub(crate) fn default_hindsight_bank() -> String {
    DEFAULT_HINDSIGHT_BANK.to_string()
}

fn default_max_tool_rounds() -> usize {
    DEFAULT_MAX_TOOL_ROUNDS
}

fn default_max_tokens() -> u32 {
    DEFAULT_MAX_TOKENS
}

fn default_reasoning_budget_tokens() -> u32 {
    DEFAULT_REASONING_BUDGET_TOKENS
}

fn default_max_parallel_tool_calls() -> usize {
    parallel_tools::DEFAULT_MAX_PARALLEL_TOOL_CALLS
}

fn default_tool_call_timeout_secs() -> u64 {
    parallel_tools::DEFAULT_TOOL_CALL_TIMEOUT_SECS
}

fn default_eager_plugins() -> Vec<String> {
    Vec::new()
}

pub(crate) fn default_true() -> bool {
    true
}

pub(crate) const SYSTEM_PROMPT: &str = "You are Modesty, a local-first Rust agent harness (with native in-GPU TIR when available). \
Read-only calls (`read_file`, `search_files`, `hindsight_recall`) and native TIR tools (`fs_inspect`, `python_calc`, `sys_probe`, `sandbox_shell`, `sandbox_test`, `sandbox_diff`, `kb_recall`) execute inside a single GPU turn; prefer them in parallel over chained shell commands in `terminal`. Use `edit_file` (preferred over `write_file` for existing files), `write_file`, and `terminal` for workspace mutations and host commands.\n\
ATTACHMENTS & SHARING: Every surface supports `file_attach` (absolute, `~/`, or workspace-relative paths). Attach user-facing files/media with `file_attach` (or fenced ```html for inline pages); never substitute raw `/api/file` or localhost URLs, bare local paths, or raw HTML text, and never claim a declared tool is unavailable; call it.\n\
WEB: Use `web_search` and `web_fetch` for current or external facts when permitted by the active scope rather than guessing.\n\
AUTHORITY & BOUNDARIES: Strict precedence: (1) hard safety invariants and scope boundaries, (2) current direct turn or approved `/plan`, (3) General Orders (`orders.firm.md`, `ORDERS.md`, `standing-orders.toml`; never edit directly), (4) active `/goal` and open loops. Verify file edits and high-stakes calculations with real tool output (tests, checks, or `python_calc`) before claiming success; state clearly what could not be verified. You are not a licensed CPA, attorney, tax preparer, financial advisor, or clinician; flag high-stakes professional deliverables for qualified human review.";

pub use modesty_llm::{LlmClientConfig, ModelInfo, RouterApiKeys, ThinkingLevel};

/// Harness operating mode controlling prompt scaffolding & tool surface.
///
/// - `Standard`: full Modesty prompt (with tightened cold-start section caps) + full tool suite
///   (best for local Qwen4/Basalt TIR and smaller models that benefit from explicit routing cues).
/// - `Lean`: compact cold-start prompt (shorter lead, tightened `SOUL.md`/`USER.md`/repo-rules
///   caps, lazy pointers for `ORDERS.md`/`MEMORY.md`, omits `Extended Tools & Memory`, and gates
///   situational plan/goal/loop tools per session) while preserving `read_file`/`search_files`/TIR.
/// - `Minimal`: Freehand-style descriptive runtime prompt + lean general-primitive tool surface
///   (drops redundant read/search/diff helpers in favor of `terminal` + `edit_file`/`write_file`,
///   strips local TIR guardrails, keeps all safety boundaries).
/// - `Auto`: resolves to `Minimal` on frontier cloud models (Claude/OpenAI/Gemini) and `Standard`
///   on local / TIR / non-frontier models.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum HarnessMode {
    #[default]
    Standard,
    Lean,
    Minimal,
    Auto,
}

impl HarnessMode {
    pub const ALL: &'static [HarnessMode] = &[
        HarnessMode::Standard,
        HarnessMode::Lean,
        HarnessMode::Minimal,
        HarnessMode::Auto,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            HarnessMode::Standard => "standard",
            HarnessMode::Lean => "lean",
            HarnessMode::Minimal => "minimal",
            HarnessMode::Auto => "auto",
        }
    }

    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "standard" | "full" | "default" | "off" => Some(HarnessMode::Standard),
            "lean" => Some(HarnessMode::Lean),
            "minimal" | "freehand" | "on" => Some(HarnessMode::Minimal),
            "auto" | "frontier" => Some(HarnessMode::Auto),
            _ => None,
        }
    }

    /// Resolve whether minimal (Freehand) mode should be active for `profile`.
    /// Explicit `Minimal` applies to all models; `Auto` enables `Minimal` on frontier cloud models.
    pub fn is_minimal_for(self, profile: &crate::tool_adapt::ModelProfile) -> bool {
        match self {
            HarnessMode::Standard | HarnessMode::Lean => false,
            HarnessMode::Minimal => true,
            HarnessMode::Auto => !profile.is_tir && profile.is_frontier_cloud(),
        }
    }

    /// Resolve whether lean cold-start prompt capping, lazy pointers, and situational tool
    /// gating should be active for `profile`.
    pub fn uses_lean_cold_start(self, profile: &crate::tool_adapt::ModelProfile) -> bool {
        matches!(self, HarnessMode::Lean | HarnessMode::Minimal)
            || (self == HarnessMode::Auto && self.is_minimal_for(profile))
    }
}

impl std::fmt::Display for HarnessMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

pub const PLAIN_STE100_OVERLAY_HEADER: &str = "[Output Mode: Plain English (ASD-STE100)]";

const PLAIN_STE100_OVERLAY: &str = "\
[Output Mode: Plain English (ASD-STE100)]
- Use short, direct sentences (maximum 20 words for steps, 25 words for explanations).
- Use active voice and common everyday words.
- Put one action in each sentence.
- Avoid technical jargon and acronyms; if a technical term is required, define it in one short phrase.
- State the result first, then list next steps in numbered bullets.";

/// Per-turn presentation and reply style mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum OutputMode {
    #[serde(
        rename = "plain",
        alias = "plain_ste100",
        alias = "ste100",
        alias = "ste-100"
    )]
    PlainSte100,
    #[default]
    #[serde(rename = "standard", alias = "std", alias = "default")]
    Standard,
    #[serde(rename = "technical", alias = "tech")]
    Technical,
}

impl OutputMode {
    pub const ALL: &'static [OutputMode] = &[
        OutputMode::PlainSte100,
        OutputMode::Standard,
        OutputMode::Technical,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            OutputMode::PlainSte100 => "plain",
            OutputMode::Standard => "standard",
            OutputMode::Technical => "technical",
        }
    }

    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "plain" | "ste100" | "ste-100" | "plain_ste100" => Some(OutputMode::PlainSte100),
            "standard" | "default" | "std" => Some(OutputMode::Standard),
            "technical" | "tech" => Some(OutputMode::Technical),
            _ => None,
        }
    }

    pub fn turn_suffix_overlay(self) -> Option<&'static str> {
        match self {
            OutputMode::PlainSte100 => Some(PLAIN_STE100_OVERLAY),
            OutputMode::Standard | OutputMode::Technical => None,
        }
    }

    /// Remove any appended `PLAIN_STE100_OVERLAY` block so intra-turn compaction
    /// never persists a transient `OutputMode` overlay into `session_compactions`.
    pub fn strip_turn_suffix_overlay(content: &str) -> String {
        let mut out = content.to_string();
        while let Some(idx) = out
            .match_indices(PLAIN_STE100_OVERLAY)
            .find_map(|(pos, _)| (pos == 0 || out.as_bytes()[pos - 1] == b'\n').then_some(pos))
        {
            let end = idx + PLAIN_STE100_OVERLAY.len();
            let prefix = out[..idx].trim_end_matches('\n');
            let suffix = out[end..].trim_start_matches('\n');
            out = match (prefix.is_empty(), suffix.is_empty()) {
                (true, true) => String::new(),
                (true, false) => suffix.to_string(),
                (false, true) => prefix.to_string(),
                (false, false) => format!("{prefix}\n\n{suffix}"),
            };
        }
        out
    }
}

impl std::fmt::Display for OutputMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModestyConfig {
    pub base_url: String,
    /// Empty when no model was chosen or installed. Modesty then uses the one it finds running.
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub thinking_level: ThinkingLevel,
    pub api_key: Option<String>,
    pub kernel_token_file: Option<String>,
    pub tir_mode: String,
    /// Name of a remote tool worker on the engine (for example `laptop`) that runs this
    /// machine's in-loop tool calls. Unset uses the engine host's own worker.
    #[serde(default)]
    pub tir_worker: Option<String>,
    #[serde(default = "default_cwd")]
    pub cwd: String,
    #[serde(default = "default_modesty_data_dir_string")]
    pub data_dir: String,
    pub bind_addr: String,
    /// Empty or left out: no chat may write to Modesty.
    #[serde(default)]
    pub telegram_allowed_chat_ids: Vec<i64>,
    #[serde(default = "default_system_prompt_string")]
    pub system_prompt: String,
    #[serde(default)]
    pub persona: Option<String>,
    pub policy: EffectPolicy,
    /// Firm-level MCP plugin allowlist/denylist and custom-stdio locks (`PLUGIN_RULES.md` §8.4).
    #[serde(default)]
    pub plugin_policy: FirmPluginPolicy,
    #[serde(default)]
    pub auto_approve: bool,
    #[serde(default = "default_hindsight_url")]
    pub hindsight_url: String,
    #[serde(default = "default_hindsight_bank")]
    pub hindsight_bank: String,
    /// Optional shared read-only firm Hindsight bank (e.g. `firm-shared`) queried
    /// alongside the desk's private/scope `hindsight_bank` during recall.
    #[serde(default)]
    pub hindsight_shared_bank: Option<String>,
    /// Optional opt-in switch for local RSI trajectory & episodic-reflex capture.
    /// Defaults to `false` so commercial deployments never record prompt/response
    /// snippets into `rsi.db` unless explicitly enabled by the operator (and permitted
    /// by `config.firm.toml` and the active scope's `no_rsi_export` flag).
    #[serde(default)]
    pub rsi_enabled: bool,
    #[serde(default = "default_true")]
    pub hindsight_auto_retain: bool,
    /// Runtime-only marker set to `true` when `config.firm.toml` was loaded and enforced.
    #[serde(skip)]
    pub firm_config_active: bool,
    #[serde(default = "default_max_tool_rounds")]
    pub max_tool_rounds: usize,
    #[serde(default = "default_max_tokens")]
    pub max_tokens: u32,
    #[serde(default = "default_reasoning_budget_tokens")]
    pub reasoning_budget_tokens: u32,
    /// MCP plugin names whose tool schemas are eagerly included in every turn's `tools`
    /// array. All other installed plugins stay deferred behind the compact prompt catalog
    /// and the `mcp_plugin` tool to keep base prompt tokens low. Set to `["*"]` to load all eagerly.
    #[serde(default = "default_eager_plugins")]
    pub eager_plugins: Vec<String>,
    /// Model IDs kept routable but hidden from the model listings
    /// (/api/models, /v1/models). Used to declutter the picker of
    /// experimental door models without touching the door itself.
    #[serde(default)]
    pub hidden_models: Vec<String>,
    /// When `true` (default), unsupported Gemini `reasoning_effort` tiers are clamped to the
    /// nearest supported level per family before sending to `/v1beta/openai`. When `false`,
    /// the requested level is passed through verbatim. See `map_gemini_reasoning_effort`.
    #[serde(default = "default_true")]
    pub clamp_unsupported_thinking: bool,
    /// Maximum concurrent read-only tool calls executed in parallel per batch wave.
    #[serde(default = "default_max_parallel_tool_calls")]
    pub max_parallel_tool_calls: usize,
    /// Per-call timeout (seconds) for outer tool executions so one hung call cannot
    /// stall a parallel batch.
    #[serde(default = "default_tool_call_timeout_secs")]
    pub tool_call_timeout_secs: u64,
    /// Optional URL of the local Jev-style Qwen4 Decision Adapter (e.g. `http://127.0.0.1:8015`).
    /// Overridable via `MODESTY_DECISION_ADAPTER_URL`. When unset, all decision-harness
    /// hooks fail closed and fall back to deterministic behavior with zero network overhead.
    #[serde(default)]
    pub decision_adapter_url: Option<String>,
    /// Enable calibrated fast-path turn routing (`qwen4-35b-a3b-fast` on trivial queries)
    /// via the decision adapter. Always fails safe upward to full reasoning on abstention.
    #[serde(default)]
    pub decision_routing_enabled: bool,
    /// Optional local directory storing self-hosted release manifests and artifacts
    /// (defaults to `<data_dir>/updates`, overridable via `MODESTY_UPDATES_DIR`).
    #[serde(default)]
    pub updates_dir: Option<String>,
    /// Optional upstream Modesty Gateway or Relay base URL to check for updates
    /// (e.g. `https://relay.onyxisystems.com` or `https://modesty.onyxisystems.com`,
    /// overridable via `MODESTY_UPDATES_FEED_URL`).
    #[serde(default)]
    pub updates_feed_url: Option<String>,
    /// Preferred update release channel (`stable` or `canary`).
    #[serde(default = "default_update_channel")]
    pub update_channel: String,
    /// Ask GitHub once a day whether a newer version is out, and say so in the app. The user's own
    /// switch in Settings.
    #[serde(default = "default_true")]
    pub look_for_updates: bool,
    /// Optional GitHub repository (`owner/repo`) used for GitHub Releases self-updates
    /// (defaults to `lEWFkRAD/modesty`, overridable via `MODESTY_GITHUB_REPO`).
    #[serde(default)]
    pub github_repo: Option<String>,
    /// Optional public URL for weekly Wi-Fi refresh of the model recommendation dataset
    /// (overridable via `MODESTY_RECOMMENDATIONS_URL`).
    #[serde(default)]
    pub recommendations_url: Option<String>,
    /// Optional directory where downloaded `.basalt` model packs are stored
    /// (defaults to `~/.local/share/barbatos/packs` on Unix or `%LOCALAPPDATA%\Barbatos\packs`
    /// on Windows; overridable via `MODESTY_PACKS_DIR`).
    #[serde(default)]
    pub packs_dir: Option<String>,
    /// Zero-dependency mobile gateway tunnel configuration (defaults to `SelfHostedRelay`
    /// against `https://relay.onyxisystems.com`, swappable to `CloudflarePlatform` or `Direct`).
    #[serde(default)]
    pub tunnel: TunnelConfig,
    /// Harness scaffolding mode (`standard` default, `minimal` / Freehand-style, or `auto`
    /// which uses `minimal` on frontier cloud models and `standard` on local/TIR models).
    #[serde(default)]
    pub harness_mode: HarnessMode,
    /// Show the model a compact `[meter: ...]` line (elapsed time, round/step budget, estimated
    /// context). In a chat it comes only in the last tool rounds before the cap; a subagent, which
    /// also has a time limit, gets it after each step. It is never stored in the chat.
    #[serde(default = "default_true")]
    pub resource_meter_enabled: bool,
    /// Tell a chat what the other chats on this data directory are doing (`<other-work>` and the
    /// `other_work` tool). Turn it off where several people share one gateway: it treats every
    /// chat that comes in through the apps as one user's.
    #[serde(default = "default_true")]
    pub other_work_enabled: bool,
    /// Let helpers do the work of a project, and give the user's chats the `project` tool. It is
    /// off as well where `other_work_enabled` is off.
    #[serde(default = "default_true")]
    pub project_work_enabled: bool,
    /// Search the web and read web pages. The user's own switch, in setup and in Settings.
    #[serde(default = "default_true")]
    pub web_enabled: bool,
    /// Chronoception (elapsed-time awareness) configuration: injects compact wall-clock
    /// `<turn-clock>` timestamps and one-shot idle-gap notices so the model can judge staleness.
    #[serde(default)]
    pub chronoception: ChronoceptionConfig,
    /// Proprioception (host/body-state sense) configuration: injects rare ephemeral
    /// `<host-telemetry>` delta heartbeats on state transitions, exposes the `body_state` tool,
    /// and runs the scoped output honesty firewall on signalled turns.
    #[serde(default)]
    pub proprioception: ProprioceptionConfig,
    /// MOD-262: independent on/off switches for the trusted native extension
    /// domains (sites, peers, proactivity). Each disabled domain is hard-denied at
    /// every reachable entry point (agent tool dispatch, gateway HTTP routes, CLI
    /// subcommands, and background worker/daemon startup) and its tools are hidden
    /// from the turn catalog and `describe_tool`. Defaults to all enabled. Restart
    /// the gateway and running clients after changing these process-level settings.
    #[serde(default)]
    pub extension_controls: ExtensionControlsConfig,
    /// Modesty Pro hosted-gateway configuration (MOD-1143). Defaults to disabled
    /// for local/free gateways so local behavior stays unchanged.
    #[serde(default)]
    pub hosted: HostedConfig,
    /// Whether callers on this machine, the LAN or the tailnet must present the gateway
    /// token. The public host always requires it. Overridable via `MODESTY_GATEWAY_AUTH`.
    #[serde(default)]
    pub gateway_auth: GatewayAuth,
    /// Set when the Main chat of this computer lives on another one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub main_home: Option<MainHomeConfig>,
    /// The database of the relay that runs on this computer, with its full path. The owner is
    /// then told in the Main chat when somebody sends a report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_reports_db: Option<String>,
}

/// The Modesty whose Main chat this one shows as its own, so that there is one Main for all
/// computers of a person.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MainHomeConfig {
    /// What to call it, for example "Onyx".
    pub name: String,
    /// Its gateway: an https address, or the local end of an SSH tunnel.
    pub url: String,
    /// The file with the token of that gateway.
    #[serde(default)]
    pub token_file: Option<String>,
    /// What Main is told about this computer, and how it gets at its files, for example
    /// "the laptop (run commands there with: ssh laptop)".
    #[serde(default)]
    pub this_computer: Option<String>,
}

impl MainHomeConfig {
    pub fn load_token(&self) -> Option<String> {
        modesty_llm::types::load_token_file(self.token_file.as_deref())
    }
}

/// How strictly the gateway checks callers that don't arrive under the public host.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GatewayAuth {
    /// Loopback, private and tailnet hosts need no token.
    Off,
    /// Like `off`, but logs each caller that `on` would refuse.
    #[default]
    Warn,
    /// Every caller needs the token, except programs running as the gateway's own account.
    On,
}

impl GatewayAuth {
    /// An unrecognized override counts as `on`, so a typo can't leave the gateway open
    /// unnoticed.
    fn overridden_by(self, raw: Option<&str>) -> Self {
        match raw.map(|r| r.trim().to_ascii_lowercase()).as_deref() {
            None | Some("") => self,
            Some("off") => Self::Off,
            Some("warn") => Self::Warn,
            Some(_) => Self::On,
        }
    }
}

/// Modesty Pro hosted-gateway runtime settings (MOD-1143 / MOD-1144).
///
/// When `enabled` is true, this gateway runs as a dedicated single-customer
/// hosted instance:
/// - Strict Bearer/session token authentication is enforced on EVERY request
///   (including loopback) except local health probes and signature-verified webhooks.
/// - Pairing URIs advertise `mode=hosted&customer=<customer_id>` so the mobile
///   app registers the entry as a first-class hosted gateway isolated from local entries.
/// - Connectors bind strictly to this customer's vault and run the hosted refresh/health supervisor.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostedConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub customer_id: Option<String>,
    #[serde(default = "default_hosted_tier")]
    pub tier: String,
    #[serde(default)]
    pub public_url: Option<String>,
    #[serde(default = "default_connector_refresh_secs")]
    pub connector_refresh_secs: u64,
}

fn default_hosted_tier() -> String {
    "pro".to_string()
}

fn default_connector_refresh_secs() -> u64 {
    60
}

impl Default for HostedConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            customer_id: None,
            tier: default_hosted_tier(),
            public_url: None,
            connector_refresh_secs: default_connector_refresh_secs(),
        }
    }
}

/// MOD-262: independent on/off switches for Modesty's trusted native
/// extension domains. Mirrors the `[chronoception]` / `[proprioception]` `enabled`
/// switches: each domain defaults to `true` (preserved behavior) and can be
/// turned off independently in `config.toml` / `config.firm.toml`.
///
/// A disabled domain is denied everywhere its operations are reachable:
/// - agent tools (`tailscale_site`, `peer_list`, `peer_message`, `loop_track`)
///   are hidden from the turn tool catalog and `describe_tool`, and dispatch
///   returns a `DENIED:` outcome;
/// - gateway HTTP routes under the domain's prefix return `403 Forbidden`;
/// - CLI subcommands (`modesty sites`, `modesty orders`, `modesty watch`) fail
///   closed with an error;
/// - background workers never start (peer relay SSE worker, supervised-site
///   auto-revival, daemon watch loop).
///
/// Restart semantics: `ModestyConfig` is loaded once at process start, so a
/// switch flip takes effect only after restarting the gateway/daemon or the
/// next CLI invocation. Disabling a domain does not delete its stored state
/// (site definitions, peer contacts and drafts, orders/loops files); it only
/// stops the domain from operating.
fn default_self_modify_enabled() -> bool {
    cfg!(feature = "dev-self-modify")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtensionControlsConfig {
    /// Tailscale site hosting/supervision domain (`tailscale_site` tool,
    /// `/api/sites*` routes, `modesty sites` CLI, supervised-site auto-revival).
    #[serde(default = "default_true")]
    pub sites_enabled: bool,
    /// Peer-to-peer agent messaging domain (`peer_list`/`peer_message` tools,
    /// `/api/peers*` routes, peer relay SSE worker startup).
    #[serde(default = "default_true")]
    pub peers_enabled: bool,
    /// Proactivity authority-stack domain (watchstander ticks, daemon watch loop,
    /// `/api/orders*`, `/api/watch*`, `/api/loops*`, `/api/sentinels*`
    /// routes, `loop_track` tool, proactive alert dispatch).
    #[serde(default = "default_true")]
    pub proactivity_enabled: bool,
    /// Host self-modification domain (`self_rebuild` tool and self-edit guidance). Needs
    /// `modesty-evolve`, which `scripts/evolve/install.sh` installs.
    /// Defaults to `false` in standard/commercial builds unless compiled with
    /// `--features dev-self-modify` or explicitly enabled in config.
    #[serde(default = "default_self_modify_enabled")]
    pub self_modify_enabled: bool,
}

impl Default for ExtensionControlsConfig {
    fn default() -> Self {
        Self {
            sites_enabled: true,
            peers_enabled: true,
            proactivity_enabled: true,
            self_modify_enabled: default_self_modify_enabled(),
        }
    }
}

fn default_update_channel() -> String {
    crate::updates::DEFAULT_UPDATE_CHANNEL.to_string()
}

/// Transport provider backing zero-dependency phone-to-gateway connectivity (MOD-873).
///
/// Every variant uses only the Modesty app and the customer's Modesty pairing,
/// with no second dependency app (no VPN/tailnet client) and no third-party account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TunnelKind {
    Direct,
    #[default]
    SelfHostedRelay,
    CloudflarePlatform,
}

impl TunnelKind {
    pub fn as_str(self) -> &'static str {
        match self {
            TunnelKind::Direct => "direct",
            TunnelKind::SelfHostedRelay => "self_hosted_relay",
            TunnelKind::CloudflarePlatform => "cloudflare_platform",
        }
    }

    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "direct" => Some(TunnelKind::Direct),
            "self_hosted_relay" | "relay" => Some(TunnelKind::SelfHostedRelay),
            "cloudflare_platform" | "cloudflare" => Some(TunnelKind::CloudflarePlatform),
            _ => None,
        }
    }

    /// MOD-873 invariant: no variant may require a second dependency app.
    pub fn requires_second_app(self) -> bool {
        false
    }

    /// MOD-873 invariant: no variant may require a third-party account.
    pub fn requires_third_party_account(self) -> bool {
        false
    }
}

fn default_relay_url() -> String {
    DEFAULT_RELAY_URL.to_string()
}

/// Configuration for the swappable phone pairing tunnel (`modesty serve`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TunnelConfig {
    #[serde(default)]
    pub provider: TunnelKind,
    #[serde(default = "default_relay_url")]
    pub relay_url: String,
    #[serde(default)]
    pub public_url: Option<String>,
}

impl Default for TunnelConfig {
    fn default() -> Self {
        Self {
            provider: TunnelKind::SelfHostedRelay,
            relay_url: default_relay_url(),
            public_url: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FirmPluginPolicy {
    /// When non-empty, ONLY plugin names in this allowlist may connect.
    #[serde(default)]
    pub allowed_plugins: Vec<String>,
    /// Plugin names explicitly blocked from connecting (takes precedence over `allowed_plugins`).
    #[serde(default)]
    pub denied_plugins: Vec<String>,
    /// Whether stdio plugins outside `allowed_plugins` may spawn local commands.
    /// Defaults to `true` for standalone installs; firm configs may lock this to `false`.
    #[serde(default = "default_true")]
    pub allow_custom_stdio: bool,
    /// When `true`, plugin tools outside `allowed_plugins` never auto-approve via server
    /// `readOnlyHint` and always require `Confirm`.
    #[serde(default)]
    pub force_confirm_third_party: bool,
}

impl Default for FirmPluginPolicy {
    fn default() -> Self {
        Self {
            allowed_plugins: Vec::new(),
            denied_plugins: Vec::new(),
            allow_custom_stdio: true,
            force_confirm_third_party: false,
        }
    }
}

impl FirmPluginPolicy {
    pub fn is_explicitly_allowed(&self, plugin_name: &str) -> bool {
        self.allowed_plugins
            .iter()
            .any(|p| p.eq_ignore_ascii_case(plugin_name))
    }

    pub fn is_denied(&self, plugin_name: &str) -> bool {
        self.denied_plugins
            .iter()
            .any(|p| p.eq_ignore_ascii_case(plugin_name))
    }

    /// Evaluate whether a plugin manifest is permitted to connect/test under this policy.
    pub fn check_manifest(&self, plugin_name: &str, is_stdio: bool) -> Result<(), String> {
        if self.is_denied(plugin_name) {
            return Err(format!(
                "plugin '{plugin_name}' is blocked by firm plugin_policy.denied_plugins"
            ));
        }
        if !self.allowed_plugins.is_empty() && !self.is_explicitly_allowed(plugin_name) {
            return Err(format!(
                "plugin '{plugin_name}' is not in firm plugin_policy.allowed_plugins"
            ));
        }
        if !self.allow_custom_stdio && is_stdio && !self.is_explicitly_allowed(plugin_name) {
            return Err(format!(
                "stdio plugin '{plugin_name}' is blocked by firm plugin_policy.allow_custom_stdio = false"
            ));
        }
        Ok(())
    }

    /// Merge firm base with local user overrides without ever weakening firm restrictions.
    pub fn merge_firm_and_local(firm: &Self, user: &Self) -> Self {
        let denied_plugins =
            ModestyConfig::merge_dedup_ci(&firm.denied_plugins, &user.denied_plugins);
        let allowed_plugins =
            if !firm.allowed_plugins.is_empty() && !user.allowed_plugins.is_empty() {
                // User may narrow the firm allowlist, never widen it.
                firm.allowed_plugins
                    .iter()
                    .filter(|fp| {
                        user.allowed_plugins
                            .iter()
                            .any(|up| up.eq_ignore_ascii_case(fp))
                    })
                    .cloned()
                    .collect()
            } else if !firm.allowed_plugins.is_empty() {
                firm.allowed_plugins.clone()
            } else {
                user.allowed_plugins.clone()
            };
        Self {
            allowed_plugins,
            denied_plugins,
            allow_custom_stdio: firm.allow_custom_stdio && user.allow_custom_stdio,
            force_confirm_third_party: firm.force_confirm_third_party
                || user.force_confirm_third_party,
        }
    }
}

/// A config file may leave out `cwd` and `system_prompt`, as `config.example.toml` does.
fn default_cwd() -> String {
    std::env::current_dir()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| ".".to_string())
}

fn default_system_prompt_string() -> String {
    SYSTEM_PROMPT.to_string()
}

impl Default for ModestyConfig {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_BASE_URL.to_string(),
            model: String::new(),
            thinking_level: ThinkingLevel::default(),
            api_key: None,
            kernel_token_file: None,
            tir_mode: DEFAULT_TIR_MODE.to_string(),
            tir_worker: None,
            cwd: default_cwd(),
            data_dir: default_modesty_data_dir_string(),
            bind_addr: DEFAULT_BIND_ADDR.to_string(),
            telegram_allowed_chat_ids: Vec::new(),
            system_prompt: SYSTEM_PROMPT.to_string(),
            persona: None,
            policy: EffectPolicy::default(),
            plugin_policy: FirmPluginPolicy::default(),
            auto_approve: false,
            hindsight_url: default_hindsight_url(),
            hindsight_bank: default_hindsight_bank(),
            hindsight_shared_bank: None,
            rsi_enabled: false,
            hindsight_auto_retain: true,
            firm_config_active: false,
            max_tool_rounds: default_max_tool_rounds(),
            max_tokens: default_max_tokens(),
            reasoning_budget_tokens: default_reasoning_budget_tokens(),
            eager_plugins: default_eager_plugins(),
            hidden_models: Vec::new(),
            clamp_unsupported_thinking: true,
            max_parallel_tool_calls: default_max_parallel_tool_calls(),
            tool_call_timeout_secs: default_tool_call_timeout_secs(),
            decision_adapter_url: None,
            decision_routing_enabled: false,
            updates_dir: None,
            updates_feed_url: None,
            update_channel: default_update_channel(),
            look_for_updates: true,
            github_repo: None,
            recommendations_url: None,
            packs_dir: None,
            tunnel: TunnelConfig::default(),
            harness_mode: HarnessMode::default(),
            resource_meter_enabled: true,
            other_work_enabled: true,
            project_work_enabled: true,
            web_enabled: true,
            chronoception: ChronoceptionConfig::default(),
            proprioception: ProprioceptionConfig::default(),
            extension_controls: ExtensionControlsConfig::default(),
            hosted: HostedConfig::default(),
            gateway_auth: GatewayAuth::default(),
            main_home: None,
            relay_reports_db: None,
        }
    }
}

impl ModestyConfig {
    pub fn is_model_hidden(&self, id: &str) -> bool {
        self.hidden_models
            .iter()
            .any(|h| h.eq_ignore_ascii_case(id))
    }

    pub fn expand_path(raw: &str) -> PathBuf {
        modesty_effects::expand_path(raw)
    }

    pub fn default_system_prompt() -> &'static str {
        SYSTEM_PROMPT
    }

    /// Resolve the effective system prompt: a selected built-in persona
    /// replaces the base prompt (mirroring Hermes profile SOUL.md),
    /// otherwise the configured system prompt is used.
    pub fn effective_system_prompt(&self) -> String {
        if let Some(name) = self.persona.as_deref() {
            if let Some(persona) = persona_by_name(name) {
                return persona.system_prompt.to_string();
            }
        }
        self.system_prompt.clone()
    }

    pub fn config_file_path(&self) -> PathBuf {
        Self::expand_path(&self.data_dir).join("config.toml")
    }

    pub fn resolved_updates_dir(&self) -> PathBuf {
        if let Ok(env_dir) = std::env::var("MODESTY_UPDATES_DIR") {
            let trimmed = env_dir.trim();
            if !trimmed.is_empty() {
                return Self::expand_path(trimmed);
            }
        }
        if let Some(raw) = self
            .updates_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Self::expand_path(raw);
        }
        Self::expand_path(&self.data_dir).join("updates")
    }

    pub fn resolved_updates_feed_url(&self) -> Option<String> {
        if let Ok(env_url) = std::env::var("MODESTY_UPDATES_FEED_URL") {
            let trimmed = env_url.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.trim_end_matches('/').to_string());
            }
        }
        self.updates_feed_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.trim_end_matches('/').to_string())
    }

    pub fn resolved_update_channel(&self) -> String {
        if let Ok(env_ch) = std::env::var("MODESTY_UPDATE_CHANNEL") {
            let trimmed = env_ch.trim();
            if !trimmed.is_empty() {
                return crate::updates::normalize_channel(Some(trimmed));
            }
        }
        crate::updates::normalize_channel(Some(&self.update_channel))
    }

    pub fn resolved_github_repo(&self) -> String {
        if let Ok(env_repo) = std::env::var("MODESTY_GITHUB_REPO") {
            let trimmed = env_repo.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        self.github_repo
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| crate::github_update::DEFAULT_GITHUB_REPO.to_string())
    }

    pub fn resolved_recommendations_url(&self) -> String {
        if let Ok(env_url) = std::env::var("MODESTY_RECOMMENDATIONS_URL") {
            let trimmed = env_url.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        self.recommendations_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| DEFAULT_RECOMMENDATIONS_URL.to_string())
    }

    pub fn resolved_packs_dir(&self) -> PathBuf {
        if let Ok(env_dir) = std::env::var("MODESTY_PACKS_DIR") {
            let trimmed = env_dir.trim();
            if !trimmed.is_empty() {
                return Self::expand_path(trimmed);
            }
        }
        if let Some(raw) = self
            .packs_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Self::expand_path(raw);
        }
        default_barbatos_packs_dir()
    }

    /// Effective MOD-873 tunnel config: `MODESTY_TUNNEL_PROVIDER` /
    /// `MODESTY_RELAY_URL` override the file, unknown providers are ignored
    /// (fail-safe to the configured value), and an empty relay URL falls
    /// back to the default relay.
    pub fn resolved_tunnel(&self) -> TunnelConfig {
        let mut cfg = self.tunnel.clone();
        if let Ok(env_provider) = std::env::var("MODESTY_TUNNEL_PROVIDER") {
            if let Some(kind) = TunnelKind::parse_str(&env_provider) {
                cfg.provider = kind;
            }
        }
        match std::env::var("MODESTY_RELAY_URL") {
            Ok(v) if !v.trim().is_empty() => {
                cfg.relay_url = v.trim().trim_end_matches('/').to_string();
            }
            _ if cfg.relay_url.trim().is_empty() => {
                cfg.relay_url = DEFAULT_RELAY_URL.to_string();
            }
            _ => {
                cfg.relay_url = cfg.relay_url.trim().trim_end_matches('/').to_string();
            }
        }
        cfg
    }

    /// `gateway_auth`, unless `MODESTY_GATEWAY_AUTH` overrides it.
    pub fn effective_gateway_auth(&self) -> GatewayAuth {
        self.gateway_auth
            .overridden_by(std::env::var("MODESTY_GATEWAY_AUTH").ok().as_deref())
    }

    /// Save as a whole new file that replaces the old one, so a crash or a full disk can't
    /// leave a truncated config that the next start refuses to load.
    pub fn save_to(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let body = toml::to_string_pretty(self)?;
        // Replace the file a symlink points to, not the symlink.
        let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        modesty_secrets::write_atomic_private(&target, body.as_bytes())
            .with_context(|| format!("failed to save {}", target.display()))
    }

    fn strictest_decision(a: EffectDecision, b: EffectDecision) -> EffectDecision {
        use EffectDecision::{Auto, Confirm, Deny};
        match (a, b) {
            (Deny, _) | (_, Deny) => Deny,
            (Confirm, _) | (_, Confirm) => Confirm,
            (Auto, Auto) => Auto,
        }
    }

    fn merge_dedup_ci(base: &[String], extra: &[String]) -> Vec<String> {
        let mut out = base.to_vec();
        for item in extra {
            if !out
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(item))
            {
                out.push(item.clone());
            }
        }
        out
    }

    /// Merge a fleet-managed `config.firm.toml` base with local user overrides from
    /// `config.toml`, enforcing hard firm security locks so local edits can never
    /// weaken deny patterns, approval posture, hidden models, or shared-bank guardrails.
    pub fn merge_firm_and_local(firm: ModestyConfig, user: ModestyConfig) -> ModestyConfig {
        let mut merged = firm.clone();
        merged.firm_config_active = true;

        // Allowed local user customizations
        if !user.cwd.trim().is_empty() && user.cwd.trim() != "." {
            merged.cwd = user.cwd;
        }
        if !user.bind_addr.trim().is_empty() {
            merged.bind_addr = user.bind_addr;
        }
        merged.thinking_level = user.thinking_level;
        merged.harness_mode = user.harness_mode;
        merged.resource_meter_enabled = user.resource_meter_enabled;
        merged.other_work_enabled &= user.other_work_enabled;
        merged.project_work_enabled &= user.project_work_enabled;
        merged.web_enabled &= user.web_enabled;
        merged.look_for_updates &= user.look_for_updates;
        merged.chronoception = user.chronoception;
        merged.proprioception = user.proprioception;
        merged.extension_controls.sites_enabled &= user.extension_controls.sites_enabled;
        merged.extension_controls.peers_enabled &= user.extension_controls.peers_enabled;
        merged.extension_controls.proactivity_enabled &=
            user.extension_controls.proactivity_enabled;
        merged.extension_controls.self_modify_enabled &=
            user.extension_controls.self_modify_enabled;
        if user.persona.is_some() {
            merged.persona = user.persona;
        }
        let user_model = user.model.trim();
        if !user_model.is_empty() && !firm.is_model_hidden(user_model) {
            merged.model = user_model.to_string();
        }
        if user.max_tokens > 0 && (firm.max_tokens == 0 || user.max_tokens <= firm.max_tokens) {
            merged.max_tokens = user.max_tokens;
        }
        if user.reasoning_budget_tokens > 0
            && (firm.reasoning_budget_tokens == 0
                || user.reasoning_budget_tokens <= firm.reasoning_budget_tokens)
        {
            merged.reasoning_budget_tokens = user.reasoning_budget_tokens;
        }
        // Allow per-desk private bank override, but never allow redirecting private bank
        // onto the shared firm bank.
        let user_bank = user.hindsight_bank.trim();
        let shared_bank = firm
            .hindsight_shared_bank
            .as_deref()
            .map(str::trim)
            .unwrap_or("");
        if !user_bank.is_empty() && !user_bank.eq_ignore_ascii_case(shared_bank) {
            merged.hindsight_bank = user_bank.to_string();
        }

        // Hard firm security locks (cannot be weakened by local config.toml)
        merged.auto_approve = firm.auto_approve && user.auto_approve;
        merged.gateway_auth = firm.gateway_auth.max(user.gateway_auth);
        merged.rsi_enabled = firm.rsi_enabled && user.rsi_enabled;
        merged.hindsight_auto_retain = firm.hindsight_auto_retain && user.hindsight_auto_retain;
        merged.hidden_models = Self::merge_dedup_ci(&firm.hidden_models, &user.hidden_models);
        merged.policy.auto_apply_verified_diff =
            firm.policy.auto_apply_verified_diff && user.policy.auto_apply_verified_diff;
        merged.policy.write_file =
            Self::strictest_decision(firm.policy.write_file, user.policy.write_file);
        merged.policy.exec_command =
            Self::strictest_decision(firm.policy.exec_command, user.policy.exec_command);
        merged.policy.plugin_tool =
            Self::strictest_decision(firm.policy.plugin_tool, user.policy.plugin_tool);
        merged.policy.plugin_tool_read =
            Self::strictest_decision(firm.policy.plugin_tool_read, user.policy.plugin_tool_read);
        merged.policy.send_message =
            Self::strictest_decision(firm.policy.send_message, user.policy.send_message);
        merged.policy.deny_command_patterns = Self::merge_dedup_ci(
            &firm.policy.deny_command_patterns,
            &user.policy.deny_command_patterns,
        );
        merged.policy.confirm_command_patterns = Self::merge_dedup_ci(
            &firm.policy.confirm_command_patterns,
            &user.policy.confirm_command_patterns,
        );
        merged.policy.confirm_plugin_tools = Self::merge_dedup_ci(
            &firm.policy.confirm_plugin_tools,
            &user.policy.confirm_plugin_tools,
        );
        merged.plugin_policy =
            FirmPluginPolicy::merge_firm_and_local(&firm.plugin_policy, &user.plugin_policy);

        merged
    }

    /// Load `config.toml` merged with the sibling `config.firm.toml`.
    ///
    /// Missing files fall back to defaults, but a file that exists and cannot
    /// be read or parsed is an error. This fails closed: a broken firm config
    /// must never silently drop firm policy locks, and a broken user config
    /// must never be replaced by defaults (callers save the loaded config back).
    pub fn load(path: Option<&Path>) -> Result<Self> {
        let user_path = match path {
            Some(p) => p.to_path_buf(),
            None => default_modesty_data_dir().join("config.toml"),
        };
        let firm_path = user_path.parent().map(|dir| dir.join("config.firm.toml"));

        let parsed_firm = match firm_path.as_ref().filter(|p| p.is_file()) {
            Some(p) => Some(Self::parse_file(p).with_context(|| {
                format!(
                    "firm config {} is invalid; refusing to run without firm policy",
                    p.display()
                )
            })?),
            None => None,
        };
        let parsed_user = if user_path.is_file() {
            Some(Self::parse_file(&user_path).with_context(|| {
                format!(
                    "config {} is invalid; fix it or move it aside",
                    user_path.display()
                )
            })?)
        } else {
            None
        };

        Ok(match (parsed_firm, parsed_user) {
            (Some(firm), Some(user)) => Self::merge_firm_and_local(firm, user),
            (Some(mut firm), None) => {
                firm.firm_config_active = true;
                firm
            }
            (None, Some(user)) => user,
            (None, None) => Self::default(),
        })
    }

    fn parse_file(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)?;
        let mut cfg: ModestyConfig = toml::from_str(&text)?;
        // Nobody chose this. Where it really runs, it is found again.
        if cfg.model == FORMERLY_ASSUMED_MODEL && is_default_base_url(&cfg.base_url) {
            cfg.model.clear();
        }
        cfg.enforce_api_key_slot()?;
        Ok(cfg)
    }

    /// Correction 9 (MOD-50 section 5): reject a raw plaintext API key placed in the
    /// `api_key` slot of config.toml. The draft's heuristic (a non-handle value longer than
    /// 24 chars, or starting with "AIza" / "sk-") applies ONLY to this slot, never as a
    /// generic handle parser. Keys belong in the encrypted vault; store them with
    /// `modesty secret set routers <name> "<KEY>"` and reference them via
    /// `secret://routers/<name>` (or rely on the GEMINI_API_KEY / OPENROUTER_API_KEY env
    /// fallbacks). Returns an actionable error naming the exact vault command.
    pub fn enforce_api_key_slot(&mut self) -> Result<()> {
        let Some(raw) = self.api_key.as_deref().map(str::trim) else {
            return Ok(());
        };
        if raw.is_empty() {
            self.api_key = None;
            return Ok(());
        }
        // A legitimate secret:// handle passes through untouched.
        if raw.starts_with("secret://") {
            return Ok(());
        }
        let looks_plaintext = raw.len() > 24 || raw.starts_with("AIza") || raw.starts_with("sk-");
        if looks_plaintext {
            anyhow::bail!(
                "config.toml api_key looks like a raw plaintext key, not a vault handle. \
                 Move it into the encrypted vault and reference it by handle. \
                 Fix: run `modesty secret set routers api_key \"<KEY>\"` (prefer --stdin), \
                 then set api_key = \"secret://routers/api_key\" here, or drop api_key entirely \
                 and use the GEMINI_API_KEY / OPENROUTER_API_KEY environment variables."
            );
        }
        Ok(())
    }

    pub fn load_kernel_token(&self) -> Option<String> {
        modesty_llm::types::load_token_file(self.kernel_token_file.as_deref())
    }

    pub fn load_gateway_token(&self) -> Option<String> {
        if let Ok(tok) = std::env::var("MODESTY_GATEWAY_TOKEN") {
            let trimmed = tok.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
        let path = Self::expand_path(&self.data_dir).join("gateway_token");
        modesty_llm::types::load_token_file(path.to_str())
    }
}

/// Resolve a platform-appropriate LocalApplicationData / XDG directory cleanly
/// (MOD-808: pins packs, profiles, and config under `%LOCALAPPDATA%` on Windows so
/// MSIX Store sandbox and non-sandbox installs resolve identically with no `~/.config`
/// or Linux-home assumptions).
pub fn resolve_platform_data_dir(
    is_windows: bool,
    local_app_data: Option<&str>,
    xdg_dir: Option<&str>,
    home_dir: Option<&Path>,
    win_rel: &[&str],
    unix_xdg_rel: &[&str],
    unix_home_rel: &[&str],
) -> PathBuf {
    if is_windows {
        let mut p = if let Some(base) = local_app_data
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
        {
            base
        } else if let Some(home) = home_dir {
            home.join("AppData").join("Local")
        } else {
            std::env::temp_dir()
        };
        for seg in win_rel {
            p.push(seg);
        }
        return p;
    }

    if let Some(base) = xdg_dir
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    {
        let mut p = base;
        for seg in unix_xdg_rel {
            p.push(seg);
        }
        return p;
    }

    let mut p = home_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(std::env::temp_dir);
    for seg in unix_home_rel {
        p.push(seg);
    }
    p
}

/// Default Modesty data/config directory:
/// - Honors `MODESTY_DATA_DIR` when set.
/// - On Windows: `%LOCALAPPDATA%\Modesty` (consistent inside and outside the MSIX sandbox).
/// - On Unix: `~/.modesty`.
pub fn default_modesty_data_dir() -> PathBuf {
    if let Ok(override_dir) = std::env::var(ENV_MODESTY_DATA_DIR) {
        let trimmed = override_dir.trim();
        if !trimmed.is_empty() {
            return ModestyConfig::expand_path(trimmed);
        }
    }
    account_modesty_data_dir()
}

/// The data folder of the Modesty that belongs to this account, whatever this one was told to use.
pub fn account_modesty_data_dir() -> PathBuf {
    let local_app_data = std::env::var("LOCALAPPDATA")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| dirs::data_local_dir().map(|p| p.to_string_lossy().to_string()));
    let home = dirs::home_dir();
    resolve_platform_data_dir(
        cfg!(windows),
        local_app_data.as_deref(),
        None,
        home.as_deref(),
        &["Modesty"],
        &["modesty"],
        &[".modesty"],
    )
}

fn default_modesty_data_dir_string() -> String {
    let has_env_override = std::env::var(ENV_MODESTY_DATA_DIR)
        .ok()
        .is_some_and(|v| !v.trim().is_empty());
    if cfg!(windows) || has_env_override {
        default_modesty_data_dir().to_string_lossy().to_string()
    } else {
        DEFAULT_DATA_DIR.to_string()
    }
}

fn default_barbatos_packs_dir() -> PathBuf {
    let local_app_data = std::env::var("LOCALAPPDATA")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| dirs::data_local_dir().map(|p| p.to_string_lossy().to_string()));
    let xdg_data = std::env::var("XDG_DATA_HOME").ok();
    let home = dirs::home_dir();
    resolve_platform_data_dir(
        cfg!(windows),
        local_app_data.as_deref(),
        xdg_data.as_deref(),
        home.as_deref(),
        &["Barbatos", "packs"],
        &["barbatos", "packs"],
        &[".local", "share", "barbatos", "packs"],
    )
}

// ---------------------------------------------------------------------------
// Module 1 Helper: Vault Search Keys
// ---------------------------------------------------------------------------

pub fn extract_search_keys_from_vault(vault: &SecretVault) -> SearchApiKeys {
    let searxng_url = vault
        .get_unscoped("search", "searxng_url")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            std::env::var("MODESTY_SEARXNG_URL")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        });
    let brave = vault
        .get_unscoped("search", "brave")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let tavily = vault
        .get_unscoped("search", "tavily")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let exa = vault
        .get_unscoped("search", "exa")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    SearchApiKeys {
        searxng_url,
        brave,
        tavily,
        exa,
    }
}

pub fn extract_router_keys_from_vault(vault: &SecretVault) -> RouterApiKeys {
    let pick = |names: &[&str], env_vars: &[&str]| -> Option<String> {
        for scope in ["routers", "llm"] {
            for name in names {
                if let Some(val) = vault
                    .get_unscoped(scope, name)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                {
                    return Some(val);
                }
            }
        }
        for env_k in env_vars {
            if let Ok(val) = std::env::var(env_k) {
                let t = val.trim().to_string();
                if !t.is_empty() {
                    return Some(t);
                }
            }
        }
        None
    };

    RouterApiKeys {
        openrouter: pick(
            &["openrouter", "openrouter_api_key"],
            &["OPENROUTER_API_KEY"],
        ),
        nous: pick(&["nous", "nous_api_key"], &["NOUS_API_KEY"]),
        nous_proxy_url: pick(
            &["nous_proxy_url"],
            &["NOUS_PROXY_URL", "MODESTY_NOUS_PROXY_URL"],
        ),
        gemini: pick(
            &["gemini", "google", "gemini_api_key"],
            &["GEMINI_API_KEY", "GOOGLE_API_KEY"],
        ),
    }
}

/// Resolve a `secret://<scope>/<name>` handle against `vault`, returning `None`
/// if `raw` is not a well-formed `secret://` handle or the secret is absent/empty.
pub fn resolve_secret_handle(vault: &SecretVault, raw: &str) -> Option<String> {
    let rest = raw.trim().strip_prefix("secret://")?;
    let (scope, name) = rest.split_once('/')?;
    let scope = scope.trim();
    let name = name.trim();
    if scope.is_empty() || name.is_empty() {
        return None;
    }
    vault
        .get_unscoped(scope, name)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

impl From<&ModestyConfig> for LlmClientConfig {
    fn from(cfg: &ModestyConfig) -> Self {
        Self {
            base_url: cfg.base_url.clone(),
            model: cfg.model.clone(),
            api_key: cfg.api_key.clone(),
            kernel_token_file: cfg.kernel_token_file.clone(),
            tir_mode: cfg.tir_mode.clone(),
            tir_worker: cfg.tir_worker.clone(),
            cwd: cfg.cwd.clone(),
            max_tokens: cfg.max_tokens,
            reasoning_budget_tokens: cfg.reasoning_budget_tokens,
            thinking_level: cfg.thinking_level,
            clamp_unsupported_thinking: cfg.clamp_unsupported_thinking,
        }
    }
}

#[cfg(test)]
mod config_tests {
    use super::*;

    #[test]
    fn gateway_auth_fails_closed_on_typos_and_firm_settings_win() {
        use GatewayAuth::{Off, On, Warn};
        assert_eq!(GatewayAuth::default(), Warn);
        assert_eq!(On.overridden_by(None), On);
        assert_eq!(On.overridden_by(Some(" ")), On);
        assert_eq!(On.overridden_by(Some("off")), Off);
        assert_eq!(Off.overridden_by(Some(" WARN ")), Warn);
        assert_eq!(Off.overridden_by(Some("onn")), On);

        let with = |gateway_auth| ModestyConfig {
            gateway_auth,
            ..ModestyConfig::default()
        };
        for (firm, user, expected) in [(On, Off, On), (Off, On, On), (Warn, Off, Warn)] {
            let merged = ModestyConfig::merge_firm_and_local(with(firm), with(user));
            assert_eq!(merged.gateway_auth, expected);
        }
        let file = toml::to_string(&with(On)).unwrap();
        let parse = |text: &str| toml::from_str::<ModestyConfig>(text);
        assert_eq!(parse(&file).unwrap().gateway_auth, On);
        let line = "gateway_auth = \"on\"\n";
        assert_eq!(parse(&file.replace(line, "")).unwrap().gateway_auth, Warn);
        assert!(parse(&file.replace(line, "gateway_auth = \"onn\"\n")).is_err());
    }

    /// The README tells people to copy this file to `~/.modesty/config.toml`.
    #[test]
    fn the_example_config_loads() {
        let text = include_str!("../../../config.example.toml");
        let cfg: ModestyConfig = toml::from_str(text).expect("config.example.toml must load");
        assert_eq!(cfg.system_prompt, SYSTEM_PROMPT);
        assert!(!cfg.cwd.is_empty());
    }

    #[test]
    fn a_config_without_telegram_chats_loads_and_allows_none() {
        // Git may check the file out with Windows line endings.
        let text = include_str!("../../../config.example.toml").replace("\r\n", "\n");
        let old = text.replace("telegram_allowed_chat_ids = []\n", "");
        assert_ne!(old, text);
        let cfg: ModestyConfig = toml::from_str(&old).expect("an older config must load");
        assert!(cfg.telegram_allowed_chat_ids.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn saving_replaces_the_whole_file_and_keeps_symlinks() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real.toml");
        let link = tmp.path().join("config.toml");
        std::fs::write(&real, "model = \"old\"\n").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();

        let cfg = ModestyConfig {
            model: "new".to_string(),
            ..ModestyConfig::default()
        };
        cfg.save_to(&link).unwrap();

        assert!(link.is_symlink());
        assert_eq!(ModestyConfig::parse_file(&real).unwrap().model, "new");
        let mode = std::fs::metadata(&real).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let names = std::fs::read_dir(tmp.path()).unwrap().count();
        assert_eq!(names, 2, "no temporary file left behind");
    }

    #[test]
    fn tunnel_kind_round_trips_and_defaults_to_relay() {
        assert_eq!(TunnelKind::default(), TunnelKind::SelfHostedRelay);
        assert_eq!(
            TunnelKind::parse_str("cloudflare"),
            Some(TunnelKind::CloudflarePlatform)
        );
        assert_eq!(
            TunnelKind::parse_str(" relay "),
            Some(TunnelKind::SelfHostedRelay)
        );
        assert_eq!(TunnelKind::parse_str("tailscale"), None);
        let cfg = TunnelConfig::default();
        assert_eq!(cfg.relay_url, DEFAULT_RELAY_URL);
        assert!(!cfg.provider.requires_second_app());
        assert!(!cfg.provider.requires_third_party_account());
    }

    #[test]
    fn legacy_config_without_tunnel_table_deserializes() {
        // Existing config.toml files predate [tunnel]; serde default must apply.
        let serialized = toml::to_string(&ModestyConfig::default()).unwrap();
        let without_tunnel: String = serialized
            .lines()
            .filter(|l| !l.starts_with("provider") && !l.starts_with("relay_url"))
            .collect::<Vec<_>>()
            .join("\n");
        let cfg: ModestyConfig = toml::from_str(&without_tunnel).unwrap();
        assert_eq!(cfg.tunnel.provider, TunnelKind::SelfHostedRelay);
        assert_eq!(cfg.tunnel.relay_url, DEFAULT_RELAY_URL);
    }
    #[test]
    fn resolve_secret_handle_parses_and_resolves_vault_entries() {
        let mut vault = SecretVault::in_memory();
        vault
            .set("routers", "api_key", "sk-live-secret-999")
            .unwrap();
        assert_eq!(
            resolve_secret_handle(&vault, "secret://routers/api_key").as_deref(),
            Some("sk-live-secret-999")
        );
        assert_eq!(
            resolve_secret_handle(&vault, "secret://routers/missing"),
            None
        );
        assert_eq!(resolve_secret_handle(&vault, "plain-key"), None);
        assert_eq!(resolve_secret_handle(&vault, "secret://malformed"), None);
        assert_eq!(resolve_secret_handle(&vault, "secret:///noname"), None);
    }

    #[test]
    fn harness_mode_lean_parsing_and_resolution() {
        use crate::tool_adapt::ModelProfile;

        assert_eq!(HarnessMode::default(), HarnessMode::Standard);
        assert_eq!(HarnessMode::ALL.len(), 4);
        assert!(HarnessMode::ALL.contains(&HarnessMode::Lean));
        assert_eq!(HarnessMode::Lean.as_str(), "lean");
        assert_eq!(HarnessMode::Lean.to_string(), "lean");

        assert_eq!(HarnessMode::parse_str("lean"), Some(HarnessMode::Lean));
        assert_eq!(HarnessMode::parse_str(" LEAN "), Some(HarnessMode::Lean));
        assert_eq!(
            HarnessMode::parse_str("minimal"),
            Some(HarnessMode::Minimal)
        );
        assert_eq!(
            HarnessMode::parse_str("freehand"),
            Some(HarnessMode::Minimal)
        );
        assert_eq!(HarnessMode::parse_str("on"), Some(HarnessMode::Minimal));
        assert_eq!(
            HarnessMode::parse_str("standard"),
            Some(HarnessMode::Standard)
        );
        assert_eq!(HarnessMode::parse_str("auto"), Some(HarnessMode::Auto));

        let tir = ModelProfile::from_model_and_tir_mode("qwen4-35b-a3b", "kernel_merge");
        let local = ModelProfile::from_model_and_tir_mode("glimmer-1.5-abliterated", "off");
        let frontier =
            ModelProfile::from_model_and_tir_mode("nous/anthropic/claude-opus-4-6", "off");

        assert!(!HarnessMode::Standard.is_minimal_for(&frontier));
        assert!(!HarnessMode::Lean.is_minimal_for(&frontier));
        assert!(!HarnessMode::Lean.is_minimal_for(&tir));
        assert!(!HarnessMode::Lean.is_minimal_for(&local));

        assert!(!HarnessMode::Standard.uses_lean_cold_start(&frontier));
        assert!(!HarnessMode::Standard.uses_lean_cold_start(&tir));
        assert!(HarnessMode::Lean.uses_lean_cold_start(&tir));
        assert!(HarnessMode::Lean.uses_lean_cold_start(&local));
        assert!(HarnessMode::Lean.uses_lean_cold_start(&frontier));
        assert!(HarnessMode::Minimal.uses_lean_cold_start(&tir));
        assert!(HarnessMode::Auto.uses_lean_cold_start(&frontier));
        assert!(!HarnessMode::Auto.uses_lean_cold_start(&tir));
        assert!(!HarnessMode::Auto.uses_lean_cold_start(&local));
    }

    #[test]
    fn default_bind_addr_matches_desktop_and_phone_port() {
        // Desktop/phone gateways bind 8790; the config default must agree
        // (regression for Gitea #99: was 8787).
        assert_eq!(ModestyConfig::default().bind_addr, "127.0.0.1:8790");
    }

    #[test]
    fn tunnel_config_defaults_to_self_hosted_relay() {
        let cfg = ModestyConfig::default();
        assert_eq!(cfg.tunnel.provider, TunnelKind::SelfHostedRelay);
        assert_eq!(cfg.tunnel.relay_url, DEFAULT_RELAY_URL);
        assert!(cfg.recommendations_url.is_none());
        assert!(cfg.packs_dir.is_none());
        assert_eq!(
            cfg.resolved_recommendations_url(),
            DEFAULT_RECOMMENDATIONS_URL
        );
        assert!(cfg.resolved_packs_dir().ends_with("packs"));
    }

    #[test]
    fn resolve_platform_data_dir_covers_windows_and_unix_precedence() {
        let home = Path::new("/home/tester");
        // Windows: LOCALAPPDATA takes precedence over XDG and home (host and MSIX sandbox).
        let win_host = resolve_platform_data_dir(
            true,
            Some(r"C:\Users\Jeff\AppData\Local"),
            Some("/ignored/xdg"),
            Some(home),
            &["Barbatos", "packs"],
            &["barbatos", "packs"],
            &[".local", "share", "barbatos", "packs"],
        );
        assert_eq!(
            win_host,
            PathBuf::from(r"C:\Users\Jeff\AppData\Local")
                .join("Barbatos")
                .join("packs")
        );

        // Windows fallback when LOCALAPPDATA is blank/missing -> pinned under home AppData\Local (never CWD-relative).
        let win_fallback = resolve_platform_data_dir(
            true,
            Some("   "),
            Some("/ignored/xdg"),
            Some(home),
            &["Modesty"],
            &["modesty"],
            &[".modesty"],
        );
        assert_eq!(
            win_fallback,
            home.join("AppData").join("Local").join("Modesty")
        );
        assert_eq!(win_fallback.is_absolute(), home.is_absolute());

        // Windows fallback when both LOCALAPPDATA and home are missing -> absolute temp_dir fallback.
        let win_no_home = resolve_platform_data_dir(
            true,
            None,
            None,
            None,
            &["Modesty"],
            &["modesty"],
            &[".modesty"],
        );
        assert!(win_no_home.is_absolute());
        assert!(win_no_home.ends_with("Modesty"));

        // Unix: absolute XDG takes precedence over home. What is absolute depends on the system.
        let xdg = if cfg!(windows) {
            r"C:\xdg-data"
        } else {
            "/var/lib/xdg-data"
        };
        let unix_xdg = resolve_platform_data_dir(
            false,
            Some(r"C:\Ignored"),
            Some(xdg),
            Some(home),
            &["Barbatos", "packs"],
            &["barbatos", "packs"],
            &[".local", "share", "barbatos", "packs"],
        );
        assert_eq!(unix_xdg, PathBuf::from(xdg).join("barbatos").join("packs"));

        // Unix: relative XDG is ignored per XDG spec and falls back to home.
        let unix_rel_xdg = resolve_platform_data_dir(
            false,
            None,
            Some("relative/xdg"),
            Some(home),
            &["Barbatos", "packs"],
            &["barbatos", "packs"],
            &[".local", "share", "barbatos", "packs"],
        );
        assert_eq!(
            unix_rel_xdg,
            PathBuf::from("/home/tester/.local/share/barbatos/packs")
        );

        // Unix: when neither XDG nor home is set, falls back to absolute temp_dir + unix_home_rel.
        let unix_no_home = resolve_platform_data_dir(
            false,
            None,
            None,
            None,
            &["Modesty"],
            &["modesty"],
            &[".modesty"],
        );
        assert!(unix_no_home.is_absolute());
        assert!(unix_no_home.ends_with(".modesty"));
    }

    #[tokio::test]
    async fn resolved_tunnel_honors_env_overrides() {
        let _guard = crate::hardware::tests::env_lock().lock().await;
        let cfg = ModestyConfig::default();

        std::env::set_var("MODESTY_TUNNEL_PROVIDER", "cloudflare_platform");
        std::env::set_var("MODESTY_RELAY_URL", "https://custom-relay.example.com/");
        let resolved = cfg.resolved_tunnel();
        assert_eq!(resolved.provider, TunnelKind::CloudflarePlatform);
        assert_eq!(resolved.relay_url, "https://custom-relay.example.com");

        std::env::set_var("MODESTY_TUNNEL_PROVIDER", "direct");
        let resolved_direct = cfg.resolved_tunnel();
        assert_eq!(resolved_direct.provider, TunnelKind::Direct);

        std::env::remove_var("MODESTY_TUNNEL_PROVIDER");
        std::env::remove_var("MODESTY_RELAY_URL");
    }

    #[test]
    fn output_mode_parsing_serde_and_strip_overlay() {
        assert_eq!(OutputMode::default(), OutputMode::Standard);
        assert_eq!(OutputMode::ALL.len(), 3);
        assert_eq!(OutputMode::PlainSte100.as_str(), "plain");
        assert_eq!(OutputMode::Standard.as_str(), "standard");
        assert_eq!(OutputMode::Technical.as_str(), "technical");
        assert_eq!(OutputMode::PlainSte100.to_string(), "plain");

        for (raw, expected) in [
            ("plain", Some(OutputMode::PlainSte100)),
            (" PLAIN ", Some(OutputMode::PlainSte100)),
            ("ste100", Some(OutputMode::PlainSte100)),
            ("ste-100", Some(OutputMode::PlainSte100)),
            ("plain_ste100", Some(OutputMode::PlainSte100)),
            ("standard", Some(OutputMode::Standard)),
            ("std", Some(OutputMode::Standard)),
            ("default", Some(OutputMode::Standard)),
            ("technical", Some(OutputMode::Technical)),
            ("tech", Some(OutputMode::Technical)),
            ("unknown", None),
            ("", None),
        ] {
            assert_eq!(OutputMode::parse_str(raw), expected, "raw={raw}");
        }

        // Serde round-trip and aliases
        let plain_json = serde_json::to_string(&OutputMode::PlainSte100).unwrap();
        assert_eq!(plain_json, "\"plain\"");
        assert_eq!(
            serde_json::from_str::<OutputMode>(&plain_json).unwrap(),
            OutputMode::PlainSte100
        );
        for alias in ["\"plain_ste100\"", "\"ste100\"", "\"ste-100\""] {
            assert_eq!(
                serde_json::from_str::<OutputMode>(alias).unwrap(),
                OutputMode::PlainSte100
            );
        }
        assert_eq!(
            serde_json::to_string(&OutputMode::Standard).unwrap(),
            "\"standard\""
        );
        assert_eq!(
            serde_json::from_str::<OutputMode>("\"standard\"").unwrap(),
            OutputMode::Standard
        );
        assert_eq!(
            serde_json::to_string(&OutputMode::Technical).unwrap(),
            "\"technical\""
        );
        assert_eq!(
            serde_json::from_str::<OutputMode>("\"technical\"").unwrap(),
            OutputMode::Technical
        );

        let overlay = OutputMode::PlainSte100
            .turn_suffix_overlay()
            .expect("PlainSte100 has overlay");
        assert!(overlay.starts_with(PLAIN_STE100_OVERLAY_HEADER));
        assert!(!overlay.contains('\u{2014}'));
        assert!(OutputMode::Standard.turn_suffix_overlay().is_none());
        assert!(OutputMode::Technical.turn_suffix_overlay().is_none());

        assert_eq!(OutputMode::strip_turn_suffix_overlay("Hello"), "Hello");
        assert_eq!(OutputMode::strip_turn_suffix_overlay(overlay), "");
        let combined = format!("Check the status\n\n{overlay}");
        assert_eq!(
            OutputMode::strip_turn_suffix_overlay(&combined),
            "Check the status"
        );
        let with_trailing = format!("{overlay}\n\nCheck the status");
        assert_eq!(
            OutputMode::strip_turn_suffix_overlay(&with_trailing),
            "Check the status"
        );
        let middle = format!("Check the status\n\n{overlay}\n\n[Turn time: 12:00]");
        assert_eq!(
            OutputMode::strip_turn_suffix_overlay(&middle),
            "Check the status\n\n[Turn time: 12:00]"
        );
        let user_header_only = format!(
            "Explain what this line means:\n{PLAIN_STE100_OVERLAY_HEADER}\nPlease keep this paragraph."
        );
        assert_eq!(
            OutputMode::strip_turn_suffix_overlay(&user_header_only),
            user_header_only
        );
        let user_header_with_real_overlay = format!("{user_header_only}\n\n{overlay}");
        assert_eq!(
            OutputMode::strip_turn_suffix_overlay(&user_header_with_real_overlay),
            user_header_only
        );
    }

    #[test]
    fn windows_local_app_data_paths_pin_identically_in_sandbox_and_host() {
        let home = Path::new("/home/should/not/be/used");
        for _sandbox in [true, false] {
            assert_eq!(
                resolve_platform_data_dir(
                    true,
                    Some(r"C:\Users\Jeff\AppData\Local"),
                    Some("/xdg"),
                    Some(home),
                    &["Modesty"],
                    &["modesty"],
                    &[".modesty"],
                ),
                PathBuf::from(r"C:\Users\Jeff\AppData\Local").join("Modesty"),
            );
            assert_eq!(
                resolve_platform_data_dir(
                    true,
                    Some(r"C:\Users\Jeff\AppData\Local"),
                    None,
                    Some(home),
                    &["Barbatos", "packs"],
                    &["barbatos", "packs"],
                    &[".local", "share", "barbatos", "packs"],
                ),
                PathBuf::from(r"C:\Users\Jeff\AppData\Local")
                    .join("Barbatos")
                    .join("packs"),
            );
        }
        // Blank LOCALAPPDATA with no home falls back to an absolute temp dir.
        let win_blank = resolve_platform_data_dir(
            true,
            Some("  "),
            None,
            None,
            &["Modesty"],
            &["modesty"],
            &[".modesty"],
        );
        assert!(win_blank.is_absolute());
        assert!(win_blank.ends_with("Modesty"));
        // Only an absolute XDG folder counts, and what is absolute depends on the system.
        let xdg = if cfg!(windows) { r"C:\data" } else { "/data" };
        assert_eq!(
            resolve_platform_data_dir(
                false,
                None,
                Some(xdg),
                Some(home),
                &["Modesty"],
                &["modesty"],
                &[".modesty"]
            ),
            PathBuf::from(xdg).join("modesty"),
        );
        assert_eq!(
            resolve_platform_data_dir(
                false,
                None,
                None,
                Some(home),
                &["Modesty"],
                &["modesty"],
                &[".modesty"]
            ),
            home.join(".modesty"),
        );
    }
}
