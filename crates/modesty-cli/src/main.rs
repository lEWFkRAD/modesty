mod jobs_worker;
mod pro;
mod setup;
mod sites;
mod update;
use std::fmt::Write as _;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

// Teenage Engineering / Braun Instrument true-color ANSI palette for interactive stderr.
mod te_ansi;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};

use modesty_core::{
    find_model_for, resolve_secret_handle, BasaltClient, CheckpointManager, HarnessMode,
    ModestyConfig, ModestyRuntime, RsiPromptSpec, ScopesFile, StreamEvent, ThinkingLevel,
};
use modesty_effects::AuditLog;
use modesty_gateways::serve_web;
use modesty_plugins::PluginRegistry;
use modesty_rsi::{RsiStore, RsiTrainConfig};
use modesty_secrets::SecretVault;
use modesty_tui::{is_tui_active, run_tui, sanitize_terminal_text};

// Lightweight zero-dependency stderr subscriber (replaces tracing-subscriber + regex/matchers)
struct StderrLogger {
    max_level: Option<tracing::Level>,
}

struct FieldFmt(String);

impl tracing::field::Visit for FieldFmt {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            let _ = write!(&mut self.0, "{value:?}");
        } else {
            let _ = write!(&mut self.0, " {}={value:?}", field.name());
        }
    }
}

impl tracing::Subscriber for StderrLogger {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        if is_tui_active() {
            return false;
        }
        self.max_level.is_some_and(|max| *metadata.level() <= max)
    }
    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        if !self.enabled(event.metadata()) {
            return;
        }
        let mut msg = FieldFmt(String::new());
        event.record(&mut msg);
        let _ = writeln!(
            io::stderr(),
            "[{} {}] {}",
            event.metadata().level(),
            event.metadata().target(),
            msg.0
        );
    }
    fn enter(&self, _span: &tracing::span::Id) {}
    fn exit(&self, _span: &tracing::span::Id) {}
}

/// Parse `RUST_LOG` directives (e.g. `info`, `modesty_core=debug,warn`, `off`)
/// by matching exact level tokens rather than substring-matching crate names.
fn parse_rust_log_level(raw: &str) -> Option<tracing::Level> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Some(tracing::Level::WARN);
    }
    let mut parsed_any = false;
    let mut saw_off = false;
    let mut highest: Option<tracing::Level> = None;
    for directive in trimmed.split(',') {
        let d = directive.trim();
        if d.is_empty() {
            continue;
        }
        let token = d.rsplit_once('=').map(|(_, lvl)| lvl).unwrap_or(d).trim();
        let lvl = match token.to_ascii_lowercase().as_str() {
            "trace" => Some(tracing::Level::TRACE),
            "debug" => Some(tracing::Level::DEBUG),
            "info" => Some(tracing::Level::INFO),
            "warn" | "warning" => Some(tracing::Level::WARN),
            "error" => Some(tracing::Level::ERROR),
            "off" => {
                parsed_any = true;
                saw_off = true;
                continue;
            }
            _ => continue,
        };
        if let Some(l) = lvl {
            parsed_any = true;
            highest = Some(match highest {
                Some(cur) if cur >= l => cur,
                _ => l,
            });
        }
    }
    if !parsed_any {
        Some(tracing::Level::WARN)
    } else if highest.is_none() && saw_off {
        None
    } else {
        highest
    }
}

fn init_logging() {
    let raw = std::env::var("RUST_LOG").unwrap_or_default();
    let max_level = parse_rust_log_level(&raw);
    let _ = tracing::subscriber::set_global_default(StderrLogger { max_level });
}

#[derive(Parser)]
#[command(
    name = "modesty",
    version,
    about = "Modesty — lightweight Rust agent harness for Barbatos TIR + Muse Glimmer"
)]
struct Cli {
    /// Path to TOML config file
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    /// Working directory passed to Basalt TIR
    #[arg(long, global = true)]
    cwd: Option<PathBuf>,
    /// Env var holding optional vault passphrase
    #[arg(long, global = true, default_value = "MODESTY_VAULT_PASSPHRASE")]
    passphrase_env: String,
    /// Auto-approve non-denied writes and commands (YOLO / AUTO-EXEC mode)
    #[arg(long, alias = "yolo", global = true)]
    auto_approve: bool,
    /// Built-in persona to use (e.g. coder, researcher, security-reviewer, accountant)
    #[arg(long, global = true)]
    persona: Option<String>,
    /// Override active model ID (e.g. inkling2-mini)
    #[arg(long, global = true)]
    model: Option<String>,
    /// Thinking / reasoning effort level (off, low, medium, high, max)
    #[arg(long, global = true)]
    thinking: Option<String>,
    /// Override data directory (portable mode, per-drive state).
    /// Wins over MODESTY_DATA_DIR and any config.toml data_dir.
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,
    /// Override Basalt base URL (e.g. a cloudflare tunnel).
    /// Wins over MODESTY_BASE_URL and any config.toml base_url.
    #[arg(long, global = true)]
    base_url: Option<String>,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Clone, Subcommand)]
enum Command {
    /// Launch the native Rust TUI cockpit
    Tui {
        #[arg(long)]
        session: Option<String>,
    },
    /// Run a single streaming turn against Basalt TIR
    Ask {
        #[arg(required = true)]
        prompt: Vec<String>,
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        show_thinking: bool,
        /// Skip spawning MCP plugin subprocesses for fastest one-shot turns
        #[arg(long)]
        no_plugins: bool,
    },
    /// Start the embedded Web UI + HTTP/SSE API (+ optional Telegram gateway)
    Serve {
        #[arg(long)]
        bind: Option<String>,
        #[arg(long)]
        telegram: bool,
    },
    /// Show live Basalt status, active plugins, and RSI scorecard
    Status,
    /// Manage encrypted secrets vault (~/.modesty/vault.enc)
    Secret {
        #[command(subcommand)]
        action: SecretAction,
    },
    /// RSI telemetry, JSONL export, and closed-loop trainer
    Rsi {
        #[command(subcommand)]
        action: RsiAction,
    },
    /// Show recent append-only audit log entries or verify the SHA-256 hash chain
    Audit {
        #[arg(long, default_value_t = 20)]
        limit: usize,
        #[command(subcommand)]
        action: Option<AuditAction>,
    },
    /// Inspect Sovereign compartmented scopes (~/.modesty/scopes.toml)
    Scope {
        #[command(subcommand)]
        action: ScopeAction,
    },
    /// List or restore git tree workspace checkpoints for a session
    /// (bare `modesty checkpoint` lists the most recent session's checkpoints)
    Checkpoint {
        #[command(subcommand)]
        action: Option<CheckpointAction>,
    },
    /// Durable long-running jobs: journal-backed, resumable multi-hour tasks
    Jobs {
        #[command(subcommand)]
        action: JobsAction,
    },
    /// Inspect or initialize General Orders (`ORDERS.md` & `standing-orders.toml`)
    Orders {
        #[command(subcommand)]
        action: OrdersAction,
    },
    /// The work Modesty has made: pages, pictures, documents, sound and other pieces
    Work {
        #[command(subcommand)]
        action: WorkAction,
    },
    /// Run or inspect the bounded ambient Watchstander heartbeat
    Watch {
        #[command(subcommand)]
        action: WatchAction,
    },
    /// Launch the Sovereign Studio Electron desktop UI
    #[command(alias = "gui", alias = "desktop")]
    Ui {
        /// Optional extra arguments forwarded to desktop/launch.sh
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Be the plugin that lets Modesty use a browser. The gateway starts this itself.
    #[command(name = modesty_browser::SUBCOMMAND, hide = true)]
    BrowserMcp,
    /// List discovered plugin manifests and active MCP tools
    Plugins,
    /// List built-in personas (mirroring Hermes profiles)
    Personas,
    /// List available backend models and active thinking level
    Models,
    /// Inspect hardware, download a model that fits, and set it up on this computer
    Setup(setup::SetupArgs),
    /// Check for, install, or publish Modesty updates (bare `modesty update` pulls latest build from GitHub)
    Update {
        /// Re-install even if already on the latest GitHub release
        #[arg(long)]
        force: bool,
        /// Check GitHub for a newer release without installing
        #[arg(long)]
        check: bool,
        /// GitHub repository in owner/repo format (defaults to lEWFkRAD/modesty or MODESTY_GITHUB_REPO)
        #[arg(long)]
        repo: Option<String>,
        /// Destination binary path override (defaults to currently running executable)
        #[arg(long)]
        dest: Option<PathBuf>,
        /// Skip running `--version` smoke check on the downloaded binary before swap
        #[arg(long)]
        skip_smoke: bool,
        /// Skip updating the Desktop GUI (`modesty-desktop` binary + desktop UI assets)
        #[arg(long)]
        no_desktop: bool,
        /// Emit machine-readable JSON
        #[arg(long)]
        json: bool,
        #[command(subcommand)]
        action: Option<update::UpdateAction>,
    },
    /// Host, supervise, discover, and manage Tailscale-hosted HTTPS sites
    Sites {
        #[command(subcommand)]
        action: sites::SitesAction,
    },
    /// Manage Modesty Pro per-customer hosted gateways, connectors, and billing lifecycle
    Pro(pro::ProArgs),
    /// Prepare a portable drive layout: binary + data dir + launcher
    Portable {
        /// Target directory on the drive (e.g. /mnt/usb/modesty)
        dir: PathBuf,
        /// Basalt base URL to bake into the drive config (e.g. tunnel URL)
        #[arg(long)]
        base_url: Option<String>,
        /// Also stamp a .desktop icon launcher for file-manager double-click
        #[arg(long)]
        desktop: bool,
        /// Copy a specific binary onto the drive instead of the running one
        /// (e.g. a Windows .exe built on another machine)
        #[arg(long)]
        binary: Option<PathBuf>,
    },
}

#[derive(Clone, Subcommand)]
enum WorkAction {
    /// List recorded pieces as JSON, newest first (reads the local record; no network)
    List {
        /// Only pinned pieces
        #[arg(long)]
        pinned: bool,
        /// Only one group: page, picture, document, sound, video, model, diagram, data, file
        #[arg(long)]
        group: Option<String>,
        #[arg(long, default_value_t = 24)]
        limit: usize,
    },
}

#[derive(Clone, Subcommand)]
enum OrdersAction {
    /// Display General Orders, firm lock posture, and operational standing orders
    Show {
        #[arg(long)]
        json: bool,
    },
    /// Create starter `ORDERS.md` and `standing-orders.toml` if not yet present
    Init,
}

#[derive(Clone, Subcommand)]
enum WatchAction {
    /// Execute a single fenced Watchstander sweep (at most 1 work item, returns [SILENT] if idle)
    Tick {
        /// Run deterministic preflight and sensors without executing model calls or ingesting cases
        #[arg(long)]
        dry_run: bool,
        /// Force a specific enabled standing order ID for this tick
        #[arg(long)]
        order: Option<String>,
        /// Output machine-readable JSON report
        #[arg(long)]
        json: bool,
    },
    /// Show Watchstander telemetry, daily background budget, and quiet-hours posture
    Status {
        #[arg(long)]
        json: bool,
    },
}

#[derive(Clone, Subcommand)]
enum SecretAction {
    /// Store a secret in the encrypted vault (prefer --stdin to keep secrets out of argv)
    Set {
        scope: String,
        name: String,
        /// Secret value (avoid passing secrets on argv; prefer --stdin)
        value: Option<String>,
        /// Read secret value from standard input
        #[arg(long)]
        stdin: bool,
    },
    List,
    Rm {
        scope: String,
        name: String,
    },
}

#[derive(Clone, Subcommand)]
enum RsiAction {
    Status {
        #[arg(long, default_value_t = 500)]
        last: usize,
    },
    Export {
        out_path: PathBuf,
        #[arg(long, default_value_t = 1000)]
        limit: usize,
        /// Join against sessions.db to export scrubbed full multi-turn trajectories (messages + reasoning + tool calls)
        #[arg(long)]
        full: bool,
    },
    Train {
        /// Actually run training (default is dry-run since live Basalt is paused during training)
        #[arg(long)]
        execute: bool,
        #[arg(long)]
        out_dir: Option<PathBuf>,
    },
    /// Run the Pillar 4 Co-Evolution Router to classify anomalies into Harness, RLVR, and Drafter queues
    Triage {
        /// Dry-run without writing proposal/queue files
        #[arg(long)]
        dry_run: bool,
        /// Optional input JSONL trace export path
        #[arg(long)]
        input: Option<PathBuf>,
    },
    /// Synthesize a zero-PII replayable eval suite (~/.modesty/rsi_eval_suite.jsonl) from frontier failures
    Synth {
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        full_export: Option<PathBuf>,
    },
    /// Run the RSI v2 Fast Loop (propose -> gate -> stage verified skill/harness bundles)
    FastLoop {
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        live_eval: bool,
        #[arg(long)]
        base_url: Option<String>,
        #[arg(long)]
        model: Option<String>,
    },
    /// Emit Modesty's real frozen system prompt, optional pinned guardrails, and active tool specs (read-only)
    PromptSpec {
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        harness_mode: Option<String>,
        #[arg(long)]
        without_pinned_guardrails: bool,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Clone, Subcommand)]
enum AuditAction {
    /// Verify the SHA-256 hash chain over ~/.modesty/audit.db
    Verify {
        /// Emit machine-readable JSON report
        #[arg(long)]
        json: bool,
    },
}

#[derive(Clone, Subcommand)]
enum ScopeAction {
    /// List configured scopes with isolation, Hindsight bank, and export flags
    List {
        /// Emit machine-readable JSON
        #[arg(long)]
        json: bool,
    },
}

#[derive(Clone, Subcommand)]
enum JobsAction {
    /// Create a job from a plan JSON file (does not run it)
    Create {
        /// Path to the plan JSON
        plan: PathBuf,
    },
    /// Run or continue a job in the foreground
    Run { job_id: String },
    /// Resume a job with scope revalidation and version pin checks
    Resume {
        job_id: String,
        /// Accept a changed version pin and re-pin the job
        #[arg(long)]
        accept_new_version: bool,
    },
    /// Show the journal-derived state of a job
    Status { job_id: String },
    /// List all jobs and their states
    List,
    /// Approve a confirm-first step (human action)
    Approve { job_id: String, step: String },
    /// Deny a confirm-first step (human action)
    Deny { job_id: String, step: String },
    /// Set the control flag: run | pause | stop | kill
    Control { job_id: String, value: String },
    /// Run the independent verifier for a job parked at its verify step
    Verify { job_id: String },
    /// One scheduler tick: heartbeat, then resume resumable jobs
    Tick,
    /// Step summaries and the completion report for a job
    Reports { job_id: String },
}

#[derive(Clone, Subcommand)]
enum CheckpointAction {
    /// List saved git tree checkpoints for a session
    List {
        session: String,
        /// Emit machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Restore workspace files to a saved session checkpoint (saves a safety backup ref first)
    Restore { session: String, turn: String },
}

fn passphrase(cli: &Cli) -> Option<String> {
    std::env::var(&cli.passphrase_env)
        .ok()
        .filter(|s| !s.is_empty())
}

fn load_config(cli: &Cli) -> Result<ModestyConfig> {
    // Resolve the data dir first: --data-dir flag > MODESTY_DATA_DIR env >
    // <data-dir>/config.toml > default (~/.modesty). This is what makes a
    // portable drive launcher work, since run.sh only sets MODESTY_DATA_DIR.
    let data_dir_override = cli.data_dir.clone().or_else(|| {
        std::env::var("MODESTY_DATA_DIR")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
    });

    let config_path: Option<PathBuf> = cli
        .config
        .clone()
        .or_else(|| data_dir_override.as_ref().map(|d| d.join("config.toml")));

    let mut cfg = ModestyConfig::load(config_path.as_deref())?;

    if let Some(d) = data_dir_override {
        cfg.data_dir = d.to_string_lossy().to_string();
    }

    if let Some(b) = cli.base_url.clone().or_else(|| {
        std::env::var("MODESTY_BASE_URL")
            .ok()
            .filter(|s| !s.trim().is_empty())
    }) {
        cfg.base_url = b;
    }

    if let Some(cwd) = &cli.cwd {
        cfg.cwd = cwd.to_string_lossy().to_string();
    }
    if cli.auto_approve {
        cfg.auto_approve = true;
    }
    if let Some(p) = &cli.persona {
        cfg.persona = Some(p.clone());
    }
    if let Some(m) = &cli.model {
        let trimmed = m.trim();
        if !trimmed.is_empty() {
            cfg.model = trimmed.to_string();
        }
    }
    if let Some(raw) = &cli.thinking {
        if let Some(lvl) = ThinkingLevel::parse_str(raw) {
            cfg.thinking_level = lvl;
        } else {
            eprintln!("warning: unknown --thinking '{raw}' (use off, low, medium, high, or max)");
        }
    }
    Ok(cfg)
}

/// How long `ask` holds its first model request for plugins that are still starting.
/// Local plugin servers measured on a busy machine answer within 0.15 s, the slowest cold one
/// within 0.8 s. Later ones stay usable in the same turn: a call to one waits for it.
const PLUGIN_START_GRACE: std::time::Duration = std::time::Duration::from_secs(1);

#[derive(Clone, Copy, PartialEq)]
enum PluginLoad {
    Skip,
    /// Return when every plugin has connected or failed.
    WaitForAll,
    /// Return when every plugin has connected or failed, or after `PLUGIN_START_GRACE`.
    WaitBriefly,
    /// Return at once.
    Background,
}

/// Connect every enabled plugin at the same time, registering each one as soon as it answers.
async fn connect_enabled_plugins(runtime: &ModestyRuntime) {
    // Snapshot manifests + secrets under short locks, then drop BOTH locks before running
    // 30-45s MCP handshakes so turns and vault writes never stall.
    let (ready, early) = {
        let reg = runtime.plugins.lock().await;
        let vault_guard = runtime.vault.read().await;
        reg.prepare_enabled_connections(&vault_guard)
    };
    for (name, res) in early {
        if let Err(err) = res {
            if err != "disabled" {
                tracing::warn!("plugin '{}' failed to prepare: {}", name, err);
                runtime.plugins.lock().await.record_error(name, err);
            }
        }
    }
    let mut join_set = tokio::task::JoinSet::new();
    for (m, resolved) in ready {
        join_set.spawn(PluginRegistry::connect_prepared(m, resolved));
    }
    while let Some(joined) = join_set.join_next().await {
        match joined {
            Ok((name, Ok((client, tools)))) => {
                let mut reg = runtime.plugins.lock().await;
                reg.register_connected(name, client, tools);
            }
            Ok((name, Err(err))) => {
                tracing::warn!("plugin '{}' failed to start: {}", name, err);
                runtime.plugins.lock().await.record_error(name, err);
            }
            Err(err) => tracing::warn!("a plugin start task failed: {}", err),
        }
    }
}

async fn build_runtime(
    cli: &Cli,
    plugin_load: PluginLoad,
) -> Result<(Arc<ModestyRuntime>, PathBuf)> {
    let cfg = load_config(cli)?;
    let data_dir = ModestyConfig::expand_path(&cfg.data_dir);
    std::fs::create_dir_all(&data_dir).context("failed to create modesty data dir")?;

    let pw = passphrase(cli);
    let vault = SecretVault::open_or_create_auto(&data_dir, pw.as_deref())
        .context("failed to open secrets vault")?;
    let runtime = ModestyRuntime::init_with_passphrase(cfg, vault, pw)
        .context("failed to initialize runtime")?;

    // Auto-load plugins from <data_dir>/plugins
    if plugin_load != PluginLoad::Skip {
        let plugins_dir = data_dir.join("plugins");
        if plugins_dir.exists() {
            let manifests = PluginRegistry::load_manifests_from_dir(&plugins_dir)
                .context("failed to load plugin manifests")?;
            if !manifests.is_empty() {
                {
                    let mut reg = runtime.plugins.lock().await;
                    for m in manifests {
                        reg.register_manifest(m);
                    }
                    reg.mark_enabled_starting();
                }
                match plugin_load {
                    PluginLoad::Skip => {}
                    PluginLoad::WaitForAll => {
                        // The errors are already logged; a stale token fails the connect below.
                        let _ =
                            modesty_gateways::refresh_expiring_oauth_plugins(&runtime, false).await;
                        connect_enabled_plugins(&runtime).await;
                    }
                    PluginLoad::WaitBriefly => {
                        // Not in the background: if this command ended during a token refresh, the
                        // new token would be lost and the connector would need a new sign-in.
                        let _ =
                            modesty_gateways::refresh_expiring_oauth_plugins(&runtime, false).await;
                        let rt_bg = runtime.clone();
                        tokio::spawn(async move { connect_enabled_plugins(&rt_bg).await });
                        let late = PluginRegistry::wait_while_starting(
                            &runtime.plugins,
                            None,
                            PLUGIN_START_GRACE,
                        )
                        .await;
                        if !late.is_empty() {
                            let names = sanitize_terminal_text(&late.join(", "));
                            eprintln!(
                                "{} {}",
                                te_ansi::ochre("▪ PLUGINS NOT READY"),
                                te_ansi::dim(&format!(
                                    "{names} · starting without them, a call to one waits for it"
                                ))
                            );
                        }
                    }
                    PluginLoad::Background => {
                        let rt_bg = runtime.clone();
                        tokio::spawn(async move {
                            // Refresh expired/expiring OAuth connectors before connecting so
                            // restarts do not fail with HTTP 401 on stale access tokens.
                            let _ = modesty_gateways::refresh_expiring_oauth_plugins(&rt_bg, false)
                                .await;
                            connect_enabled_plugins(&rt_bg).await;
                        });
                    }
                }
            }
        }
    }

    Ok((runtime, data_dir))
}

/// The terminal app works without the gateway, so it looks after the local model itself.
async fn run_tui_with_engine(runtime: Arc<ModestyRuntime>, session: Option<String>) -> Result<()> {
    let engine = Arc::new(modesty_core::EngineSupervisor::new());
    tokio::spawn(engine.clone().keep_managed_engine_running(runtime.clone()));
    let result = run_tui(runtime, session).await;
    engine.shut_down().await;
    result
}

fn cmd_personas() -> Result<()> {
    println!("Built-in personas (mirroring Hermes profiles):");
    for p in modesty_core::personas::BUILTIN_PERSONAS {
        println!("  {:<20} {}", p.name, p.description);
    }
    println!();
    println!("Select with: modesty --persona <name> ...");
    Ok(())
}

/// Prepare a portable drive layout: copy the binary, create the data dir,
/// write a launcher, and (optionally) a .desktop icon.
///
/// Layout produced:
///   <dir>/modesty        (binary)
///   <dir>/data/          (sessions, vault, memory, backups, plugins)
///   <dir>/run.sh         (Linux/macOS launcher)
///   <dir>/run.bat        (Windows launcher)
///   <dir>/modesty.desktop (optional icon launcher)
/// Best-effort chmod +x, Unix only. Windows ignores file modes so this is a no-op there.
fn chmod_755(#[allow(unused_variables)] path: &std::path::Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755));
    }
}

fn cmd_portable(
    dir: PathBuf,
    base_url: Option<&str>,
    desktop: bool,
    binary: Option<&std::path::Path>,
) -> Result<()> {
    std::fs::create_dir_all(&dir).context("failed to create portable target dir")?;
    let dir = dir
        .canonicalize()
        .context("failed to resolve portable target dir")?;

    let data_dir = dir.join("data");
    std::fs::create_dir_all(&data_dir).context("failed to create portable data dir")?;

    // Copy the target binary so the drive is self-contained. Defaults to the
    // running binary; --binary lets you stamp a build made elsewhere.
    let exe = match binary {
        Some(p) => p.to_path_buf(),
        None => std::env::current_exe().context("failed to locate current modesty binary")?,
    };
    let bin_name = exe
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "modesty".to_string());
    if bin_name.is_empty()
        || !bin_name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        anyhow::bail!(
            "refusing unsafe binary filename '{}' for portable launcher (allowed: [A-Za-z0-9._-]+)",
            bin_name
        );
    }
    let dest_bin = dir.join(&bin_name);
    let same_file = exe
        .canonicalize()
        .ok()
        .zip(dest_bin.canonicalize().ok())
        .is_some_and(|(a, b)| a == b);
    if !same_file {
        std::fs::copy(&exe, &dest_bin).context("failed to copy modesty binary to drive")?;
    }
    chmod_755(&dest_bin);

    // Write (or refresh) the drive config, baking in the tunnel URL if given.
    let cfg_path = data_dir.join("config.toml");
    if base_url.is_some() || !cfg_path.exists() {
        let mut cfg = ModestyConfig::load(Some(&cfg_path))?;
        cfg.data_dir = "./data".to_string();
        if let Some(b) = base_url {
            cfg.base_url = b.to_string();
        }
        cfg.save_to(&cfg_path)
            .context("failed to write drive config")?;
    }

    // Launchers: run.sh for Unix, run.bat for Windows.
    let run_sh = dir.join("run.sh");
    std::fs::write(
        &run_sh,
        format!(
            "#!/bin/sh\nDIR=\"$(cd \"$(dirname \"$0\")\" && pwd)\"\nexport MODESTY_DATA_DIR=\"$DIR/data\"\nexec \"$DIR/{bin}\" \"$@\"\n",
            bin = bin_name
        ),
    )
    .context("failed to write run.sh launcher")?;
    chmod_755(&run_sh);

    let run_bat = dir.join("run.bat");
    std::fs::write(
        &run_bat,
        format!(
            "@echo off\r\nset \"MODESTY_DATA_DIR=%~dp0data\"\r\n\"%~dp0{bin}\" %*\r\n",
            bin = bin_name
        ),
    )
    .context("failed to write run.bat launcher")?;

    if desktop {
        let desktop_path = dir.join("modesty.desktop");
        std::fs::write(
            &desktop_path,
            "[Desktop Entry]\nType=Application\nName=Modesty\nComment=Portable Modesty on a drive\nExec=sh -c 'exec \"$(dirname \"$1\")/run.sh\"' _ %k\nTerminal=true\nCategories=Utility;\n",
        )
        .context("failed to write .desktop launcher")?;
    }

    println!("Portable Modesty ready:");
    println!("  drive:    {}", dir.display());
    println!("  binary:   {}", dest_bin.display());
    println!("  data:     {}", data_dir.display());
    println!("  launch:   {}", run_sh.display());
    if desktop {
        println!("  icon:     {}", dir.join("modesty.desktop").display());
    }
    println!();
    println!("Plug the drive in, then double-click run.sh (Linux), run.bat (Windows),");
    println!("or modesty.desktop (icon). The brain stays home; the drive holds local state.");
    println!();
    println!("Note: the drive carries a copy of the binary, so re-run `modesty portable`");
    println!("after a rebuild to refresh it. The drive also holds the vault key,");
    println!("so treat it as a small keyring. Set MODESTY_VAULT_PASSPHRASE to force");
    println!("passphrase-only mode instead of master.key.");
    Ok(())
}

async fn prompt_ask_user_stdin(
    question: String,
    options: Vec<String>,
    multi_select: bool,
) -> Result<(String, Vec<String>)> {
    tokio::task::spawn_blocking(move || {
        eprintln!("\n[QUESTION] {question}");
        for (idx, opt) in options.iter().enumerate() {
            eprintln!("  {}. {opt}", idx + 1);
        }
        if multi_select && !options.is_empty() {
            eprint!("Answer (comma-separated numbers or text): ");
        } else {
            eprint!("Answer: ");
        }
        io::stderr().flush()?;
        let mut line = String::new();
        io::stdin().lock().read_line(&mut line)?;
        let trimmed = line.trim().to_string();
        let selected: Vec<String> = if multi_select && !options.is_empty() {
            trimmed
                .split(',')
                .filter_map(|part| part.trim().parse::<usize>().ok())
                .filter(|&n| n >= 1 && n <= options.len())
                .map(|n| options[n - 1].clone())
                .collect()
        } else if let Ok(n) = trimmed.parse::<usize>() {
            if n >= 1 && n <= options.len() {
                vec![options[n - 1].clone()]
            } else {
                vec![]
            }
        } else {
            vec![]
        };
        let answer = if !selected.is_empty() {
            selected.join(", ")
        } else {
            trimmed
        };
        Ok::<(String, Vec<String>), anyhow::Error>((answer, selected))
    })
    .await
    .context("stdin reader task failed")?
}

async fn prompt_approve_stdin(pid: String) -> Result<bool> {
    tokio::task::spawn_blocking(move || {
        eprint!("Approve pending effect {pid}? [y/N]: ");
        io::stderr().flush()?;
        let mut line = String::new();
        io::stdin().lock().read_line(&mut line)?;
        Ok::<bool, anyhow::Error>(matches!(
            line.trim().to_ascii_lowercase().as_str(),
            "y" | "yes"
        ))
    })
    .await
    .context("approval stdin task failed")?
}

async fn cmd_ask(
    cli: &Cli,
    prompt: Vec<String>,
    session: Option<String>,
    show_thinking: bool,
    no_plugins: bool,
) -> Result<()> {
    let plugin_load = if no_plugins {
        PluginLoad::Skip
    } else {
        PluginLoad::WaitBriefly
    };
    let (runtime, _dir) = build_runtime(cli, plugin_load).await?;
    let sid = match session {
        Some(id) if !id.is_empty() => id,
        _ => runtime.create_session().await,
    };
    let prompt_text = prompt.join(" ");
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<StreamEvent>();
    let rt_task = runtime.clone();
    let sid_task = sid.clone();
    let tx_task = tx.clone();

    let handle = tokio::spawn(async move {
        if let Err(e) = rt_task
            .run_turn(&sid_task, &prompt_text, tx_task.clone())
            .await
        {
            let _ = tx_task.send(StreamEvent::Error {
                message: e.to_string(),
            });
        }
    });
    drop(tx);

    let mut stdout = io::stdout();
    let mut pending_ids = Vec::new();
    while let Some(ev) = rx.recv().await {
        match ev {
            StreamEvent::ContentDelta { text } => {
                stdout.write_all(text.as_bytes())?;
                stdout.flush()?;
            }
            StreamEvent::ReasoningDelta { text } => {
                if show_thinking {
                    eprint!("{}", text);
                }
            }
            StreamEvent::TirHop {
                tool,
                summary,
                latency_ms,
                ok,
                ..
            } => {
                let tag = if ok {
                    te_ansi::cobalt(&format!("▪ STEP {}", sanitize_terminal_text(&tool)))
                } else {
                    te_ansi::ochre(&format!("▪ STEP {}", sanitize_terminal_text(&tool)))
                };
                eprintln!(
                    "\n{tag} {} {}",
                    te_ansi::dim(&format!("{latency_ms:.1}ms")),
                    sanitize_terminal_text(&summary)
                );
            }
            StreamEvent::KvRollback {
                tokens_reclaimed,
                tool,
            } => {
                eprintln!(
                    "\n{} {}",
                    te_ansi::ochre("▪ KV ROLLBACK"),
                    te_ansi::dim(&format!(
                        "-{tokens_reclaimed} tok after {}",
                        sanitize_terminal_text(&tool)
                    ))
                );
            }
            StreamEvent::KvFold {
                hops_compressed,
                tokens_saved,
            } => {
                eprintln!(
                    "\n{} {}",
                    te_ansi::ochre("▪ KV FOLD"),
                    te_ansi::dim(&format!("{hops_compressed} steps · -{tokens_saved} tok"))
                );
            }
            StreamEvent::ToolCallProgress { .. } => {}
            StreamEvent::ToolCallHeartbeat { .. } => {}
            StreamEvent::UserMessage { .. } => {}
            StreamEvent::ToolCallPending { approval } => {
                eprintln!(
                    "\n{} {} — {}",
                    te_ansi::orange(&format!("▲ APPROVAL {:?}", approval.risk)),
                    te_ansi::stone(approval.request.kind_name()),
                    sanitize_terminal_text(&runtime.scrub(&approval.summary))
                );
                pending_ids.push(approval.id);
            }
            StreamEvent::ToolExecuted { tool, outcome, .. } => {
                eprintln!(
                    "\n{} {}",
                    te_ansi::mint(&format!(
                        "▪ {} · {}",
                        sanitize_terminal_text(&tool),
                        sanitize_terminal_text(&outcome.status)
                    )),
                    sanitize_terminal_text(&outcome.output)
                );
            }
            StreamEvent::FileAttached {
                name, size, label, ..
            } => {
                let l = label.as_deref().unwrap_or(name.as_str());
                eprintln!(
                    "\n{} {} {}",
                    te_ansi::cobalt("▪ FILE"),
                    l,
                    te_ansi::dim(&format!("({size})"))
                );
            }
            StreamEvent::TodoUpdated { items } => {
                let done = items.iter().filter(|i| i.status == "done").count();
                eprintln!(
                    "\n{} {}",
                    te_ansi::mint("▪ TASKS"),
                    te_ansi::dim(&format!("{done}/{}", items.len()))
                );
            }
            StreamEvent::AskUser {
                id,
                question,
                options,
                multi_select,
            } => {
                let (answer, selected) =
                    prompt_ask_user_stdin(question, options, multi_select).await?;
                let _ = runtime.resolve_ask_user(&id, answer, selected).await;
            }
            StreamEvent::SubagentStart {
                id,
                role,
                persona,
                prompt_preview,
            } => {
                eprintln!(
                    "\n{} {}",
                    te_ansi::cobalt(&format!("▪ AGENT {id} {role}/{persona}")),
                    prompt_preview
                );
            }
            StreamEvent::SubagentDone {
                id,
                role,
                status,
                elapsed_ms,
                tir_hops,
                ..
            } => {
                eprintln!(
                    "\n{} {}",
                    te_ansi::mint(&format!("▪ AGENT DONE {id} {role}")),
                    te_ansi::dim(&format!("{status} · {tir_hops} steps · {elapsed_ms}ms"))
                );
            }
            StreamEvent::CheckpointCreated {
                turn_id, tree_hash, ..
            } => {
                let end = tree_hash.floor_char_boundary(tree_hash.len().min(10));
                let short = &tree_hash[..end];
                eprintln!(
                    "\n{} {}",
                    te_ansi::mint("▪ CHECKPOINT"),
                    te_ansi::dim(&format!("turn={turn_id} tree={short}"))
                );
            }
            StreamEvent::Done { trace } => {
                let kv_tok = trace.prompt_tokens + trace.completion_tokens;
                let model_ctx = runtime.basalt.fetch_status().await.ctx;
                if model_ctx > 0 {
                    let kv_bar = te_ansi::kv_led(kv_tok, model_ctx, 12);
                    eprintln!(
                        "\n{} {} {} {} {}",
                        te_ansi::orange("▲"),
                        te_ansi::dim(&format!(
                            "{} steps · {:.0} tok/s",
                            trace.tir_hops.len() + trace.client_tool_calls as usize,
                            trace.decode_tok_s
                        )),
                        te_ansi::dim("· KV"),
                        kv_bar,
                        te_ansi::dim(&format!("{kv_tok}/{model_ctx} tok"))
                    );
                } else {
                    eprintln!(
                        "\n{} {} {}",
                        te_ansi::orange("▲"),
                        te_ansi::dim(&format!(
                            "{} steps · {:.0} tok/s",
                            trace.tir_hops.len() + trace.client_tool_calls as usize,
                            trace.decode_tok_s
                        )),
                        te_ansi::dim(&format!("· {kv_tok} tok"))
                    );
                }
            }
            StreamEvent::SubagentProgress {
                id,
                role,
                step,
                max_steps,
                activity,
                ..
            } => {
                eprintln!(
                    "\n{} {} {}",
                    te_ansi::orange("▸ SUBAGENT"),
                    te_ansi::dim(&format!("{role} ({id}) {step}/{max_steps}")),
                    te_ansi::dim(&activity)
                );
            }
            StreamEvent::Error { message } => {
                eprintln!("\n{} {message}", te_ansi::red("✕ ERROR"));
            }
        }
    }
    let _ = handle.await;
    stdout.write_all(b"\n")?;
    stdout.flush()?;

    while !pending_ids.is_empty() {
        let batch = std::mem::take(&mut pending_ids);
        let mut any_decided = false;
        for pid in batch {
            let approve = prompt_approve_stdin(pid.clone()).await?;
            let (dtx, _drx) = tokio::sync::mpsc::unbounded_channel();
            let out = runtime.decide_approval(&pid, approve, dtx).await?;
            eprintln!("[EFFECT {}] {}", out.status, out.output);
            any_decided = true;
        }
        if any_decided && !runtime.effects.has_pending_for_session(&sid) {
            let (ctx, mut crx) = tokio::sync::mpsc::unbounded_channel::<StreamEvent>();
            let rt_c = runtime.clone();
            let sid_c = sid.clone();
            let ctx_c = ctx.clone();
            let ch = tokio::spawn(async move {
                if let Err(e) = rt_c.continue_turn(&sid_c, ctx_c.clone()).await {
                    let _ = ctx_c.send(StreamEvent::Error {
                        message: e.to_string(),
                    });
                }
            });
            drop(ctx);
            while let Some(ev) = crx.recv().await {
                match ev {
                    StreamEvent::ContentDelta { text } => {
                        let safe = sanitize_terminal_text(&runtime.scrub(&text));
                        stdout.write_all(safe.as_bytes())?;
                        stdout.flush()?;
                    }
                    StreamEvent::ReasoningDelta { text } => {
                        if show_thinking {
                            eprint!("{}", sanitize_terminal_text(&runtime.scrub(&text)));
                        }
                    }
                    StreamEvent::TirHop {
                        tool,
                        summary,
                        latency_ms,
                        ok,
                        ..
                    } => {
                        let mark = if ok { "⚡" } else { "⚠" };
                        let safe = sanitize_terminal_text(&runtime.scrub(&summary));
                        eprintln!("\n[TIR {mark} {tool} {latency_ms:.1}ms] {safe}");
                    }
                    StreamEvent::KvRollback {
                        tokens_reclaimed,
                        tool,
                    } => {
                        eprintln!("\n[KV-ROLLBACK -{tokens_reclaimed} tok after {tool}]");
                    }
                    StreamEvent::KvFold {
                        hops_compressed,
                        tokens_saved,
                    } => {
                        eprintln!("\n[KV-FOLD {hops_compressed} hops, -{tokens_saved} tok]");
                    }
                    StreamEvent::ToolCallProgress { .. } => {}
                    StreamEvent::ToolCallHeartbeat { .. } => {}
                    StreamEvent::UserMessage { .. } => {}
                    StreamEvent::ToolCallPending { approval } => {
                        eprintln!(
                            "\n[APPROVAL REQUIRED {:?}] {} — {}",
                            approval.risk,
                            approval.request.kind_name(),
                            approval.summary
                        );
                        pending_ids.push(approval.id);
                    }
                    StreamEvent::ToolExecuted { tool, outcome, .. } => {
                        eprintln!("\n[EFFECT {tool} -> {}] {}", outcome.status, outcome.output);
                    }
                    StreamEvent::FileAttached {
                        name, size, label, ..
                    } => {
                        let l = label.as_deref().unwrap_or(name.as_str());
                        eprintln!("\n[ATTACHED] {} ({})", l, size);
                    }
                    StreamEvent::TodoUpdated { items } => {
                        let done = items.iter().filter(|i| i.status == "done").count();
                        eprintln!("\n[CHECKLIST] {done}/{} items", items.len());
                    }
                    StreamEvent::AskUser {
                        id,
                        question,
                        options,
                        multi_select,
                    } => {
                        let (answer, selected) =
                            prompt_ask_user_stdin(question, options, multi_select).await?;
                        let _ = runtime.resolve_ask_user(&id, answer, selected).await;
                    }
                    StreamEvent::SubagentStart {
                        id,
                        role,
                        persona,
                        prompt_preview,
                    } => {
                        eprintln!("\n[SUBAGENT START {id} {role}/{persona}] {prompt_preview}");
                    }
                    StreamEvent::SubagentDone {
                        id,
                        role,
                        status,
                        elapsed_ms,
                        tir_hops,
                        ..
                    } => {
                        eprintln!(
                            "\n[SUBAGENT DONE {id} {role}] status={status} tir_hops={tir_hops} elapsed={elapsed_ms}ms"
                        );
                    }
                    StreamEvent::CheckpointCreated {
                        turn_id, tree_hash, ..
                    } => {
                        let end = tree_hash.floor_char_boundary(tree_hash.len().min(10));
                        let short = &tree_hash[..end];
                        eprintln!("\n[CHECKPOINT] turn={turn_id} tree={short}");
                    }
                    StreamEvent::Done { trace } => {
                        eprintln!(
                            "\n--- continued session={} tir_hops={} rollbacks={} decode={:.1} tok/s ---",
                            sid,
                            trace.tir_hops.len(),
                            trace.kv_rollbacks,
                            trace.decode_tok_s
                        );
                    }
                    StreamEvent::SubagentProgress {
                        id,
                        role,
                        step,
                        max_steps,
                        activity,
                        ..
                    } => {
                        eprintln!("\n[SUBAGENT] {role} ({id}) {step}/{max_steps} · {activity}");
                    }
                    StreamEvent::Error { message } => {
                        eprintln!("\n[ERROR] {message}");
                    }
                }
            }
            let _ = ch.await;
            stdout.write_all(b"\n")?;
            stdout.flush()?;
        }
    }

    Ok(())
}

/// Resolve a `secret://` api_key from the vault into a bare `BasaltClient`,
/// mirroring ModestyRuntime. `BasaltClient::new` deliberately drops
/// `secret://` handles, so without this status/models would send no bearer
/// at all; plain keys keep their existing behaviour, and an unresolvable
/// handle leaves the default (no bearer) rather than sending the literal handle.
fn basalt_with_resolved_key(cli: &Cli, cfg: &ModestyConfig) -> BasaltClient {
    let basalt = BasaltClient::new(cfg);
    let Some(raw) = cfg
        .api_key
        .as_deref()
        .filter(|k| k.trim().starts_with("secret://"))
    else {
        return basalt;
    };
    let data_dir = ModestyConfig::expand_path(&cfg.data_dir);
    if let Ok(vault) = SecretVault::open_or_create_auto(&data_dir, passphrase(cli).as_deref()) {
        if let Some(key) = resolve_secret_handle(&vault, raw) {
            basalt.set_local_api_key(Some(key));
        }
    }
    basalt
}

async fn cmd_status(cli: &Cli) -> Result<()> {
    let cfg = load_config(cli)?;
    let data_dir = ModestyConfig::expand_path(&cfg.data_dir);
    let basalt = basalt_with_resolved_key(cli, &cfg);
    // First, because it can change which server is asked.
    let active = find_model_for(&cfg, &basalt).await;
    let st = basalt.fetch_status().await;
    let tok_ok = cfg.load_kernel_token().is_some();
    println!("Modesty Status");
    println!("  endpoint:     {}", basalt.base_url());
    println!(
        "  model:        {} (thinking={})",
        shown_model(&active),
        cfg.thinking_level
    );
    println!("  tir_mode:     {}", basalt.tir_mode());
    println!(
        "  kernel_token: {}",
        if tok_ok { "loaded" } else { "missing" }
    );
    if st.reachable {
        println!(
            "  basalt:       {} (loaded={}, ctx={})",
            st.model, st.loaded, st.ctx
        );
        if st.telemetry {
            println!(
                "  gpu_vram:     {:.1} / {:.1} MiB ({:.0}°C)",
                st.vram_used_mib, st.vram_total_mib, st.temp_c
            );
        } else {
            // Remote front end without /status: unknown, not zero.
            println!("  gpu_vram:     n/a (backend serves no /status)");
        }
    } else {
        println!("  basalt:       unreachable");
    }
    let manifests =
        PluginRegistry::load_manifests_from_dir(data_dir.join("plugins")).unwrap_or_default();
    let enabled = manifests.iter().filter(|m| m.enabled).count();
    println!("  plugins:      {} configured plugin(s)", enabled);
    let rsi_path = data_dir.join("rsi.db");
    if rsi_path.exists() {
        let rsi = RsiStore::open(&rsi_path)?;
        let sc = rsi.scorecard(500)?;
        println!("\n{}", RsiStore::format_scorecard(&sc));
    }
    Ok(())
}

fn shown_model(active: &str) -> &str {
    if active.is_empty() {
        "none yet"
    } else {
        active
    }
}

async fn cmd_models(cli: &Cli) -> Result<()> {
    let cfg = load_config(cli)?;
    let basalt = basalt_with_resolved_key(cli, &cfg);
    let active = find_model_for(&cfg, &basalt).await;
    let models = basalt.fetch_models(&active).await;
    println!("Active model:    {}", shown_model(&active));
    println!(
        "Thinking level:  {} (options: off, low, medium, high, max)",
        cfg.thinking_level
    );
    println!("\nAvailable models ({}):", models.len());
    for m in models {
        let mark = if m.id == active { "*" } else { " " };
        let loaded = if m.loaded { " [loaded]" } else { "" };
        let ctx = m
            .max_model_len
            .map(|c| format!(" ({}K ctx)", c / 1024))
            .unwrap_or_default();
        println!(" {mark} {:<24} {}{}{}", m.id, m.owned_by, ctx, loaded);
    }
    Ok(())
}

fn cmd_secret(cli: &Cli, action: SecretAction) -> Result<()> {
    let cfg = load_config(cli)?;
    let dir = ModestyConfig::expand_path(&cfg.data_dir);
    std::fs::create_dir_all(&dir)?;
    let mut vault = SecretVault::open_or_create_auto(&dir, passphrase(cli).as_deref())
        .context("failed to open vault")?;
    match action {
        SecretAction::Set {
            scope,
            name,
            value,
            stdin,
        } => {
            use std::io::{IsTerminal, Read};
            let secret_val = if stdin || (value.is_none() && !io::stdin().is_terminal()) {
                let mut buf = String::new();
                io::stdin()
                    .read_to_string(&mut buf)
                    .context("failed to read secret value from stdin")?;
                buf.trim_end_matches(&['\r', '\n'][..]).to_string()
            } else if let Some(v) = value {
                eprintln!(
                    "warning: passing secrets via command-line argument may expose them in shell history and process listings; prefer `modesty secret set {scope} {name} --stdin`"
                );
                v
            } else {
                eprint!("Enter secret value for secret://{scope}/{name} (or pass --stdin): ");
                io::stderr().flush()?;
                let mut line = String::new();
                io::stdin().lock().read_line(&mut line)?;
                line.trim_end_matches(&['\r', '\n'][..]).to_string()
            };
            if secret_val.is_empty() {
                anyhow::bail!("secret value cannot be empty");
            }
            vault.set(&scope, &name, &secret_val)?;
            println!("stored secret://{scope}/{name}");
        }
        SecretAction::List => {
            let handles = vault.list_handles();
            if handles.is_empty() {
                println!("(vault empty)");
            } else {
                for h in handles {
                    println!("{h}");
                }
            }
        }
        SecretAction::Rm { scope, name } => {
            let removed = vault.remove(&scope, &name)?;
            println!(
                "{}",
                if removed {
                    format!("removed secret://{scope}/{name}")
                } else {
                    format!("not found: secret://{scope}/{name}")
                }
            );
        }
    }
    Ok(())
}

fn resolve_fast_loop_defaults(
    cfg: &ModestyConfig,
    base_url: Option<&str>,
    model: Option<&str>,
) -> (String, String) {
    let resolved_url = match base_url.map(str::trim).filter(|s| !s.is_empty()) {
        Some(explicit) => explicit.to_string(),
        None => {
            let trimmed = cfg.base_url.trim().trim_end_matches('/');
            let stripped = trimmed
                .strip_suffix("/v1")
                .or_else(|| trimmed.strip_suffix("/V1"))
                .unwrap_or(trimmed)
                .trim_end_matches('/');
            if stripped.is_empty() {
                "http://127.0.0.1:8010".to_string()
            } else {
                stripped.to_string()
            }
        }
    };
    let resolved_model = match model.map(str::trim).filter(|s| !s.is_empty()) {
        Some(explicit) => explicit.to_string(),
        None => {
            let m = cfg.model.trim();
            if m.is_empty() {
                "glimmer-1.5-abliterated".to_string()
            } else {
                m.to_string()
            }
        }
    };
    (resolved_url, resolved_model)
}

async fn build_rsi_prompt_spec_readonly(
    cli: &Cli,
    model: Option<&str>,
    harness_mode: Option<&str>,
    without_pinned_guardrails: bool,
) -> Result<RsiPromptSpec> {
    let harness_override = match harness_mode.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => Some(HarnessMode::parse_str(raw).ok_or_else(|| {
            anyhow::anyhow!("unknown --harness-mode '{raw}' (use standard, lean, minimal, or auto)")
        })?),
        None => None,
    };
    // Read-only initialization: no plugins -> zero MCP subprocesses.
    let (runtime, _dir) = build_runtime(cli, PluginLoad::Skip).await?;
    Ok(runtime
        .rsi_prompt_spec(model, harness_override, !without_pinned_guardrails)
        .await)
}

fn cmd_rsi(cli: &Cli, action: RsiAction) -> Result<()> {
    if let RsiAction::PromptSpec {
        model,
        harness_mode,
        without_pinned_guardrails,
        json,
    } = action
    {
        let spec = current_thread_rt()?.block_on(build_rsi_prompt_spec_readonly(
            cli,
            model.as_deref(),
            harness_mode.as_deref(),
            without_pinned_guardrails,
        ))?;
        if json {
            println!("{}", serde_json::to_string_pretty(&spec)?);
        } else {
            println!("model: {}", spec.model);
            println!("harness_mode: {}", spec.harness_mode);
            println!("is_cloud: {}", spec.is_cloud);
            println!("is_tir: {}", spec.is_tir);
            println!("tools: {}", spec.tools.len());
            println!(
                "has_pinned_guardrails: {}",
                spec.pinned_guardrails_block.is_some()
            );
            println!("\n{}", spec.system_prompt);
        }
        return Ok(());
    }
    let cfg = load_config(cli)?;
    let dir = ModestyConfig::expand_path(&cfg.data_dir);
    std::fs::create_dir_all(&dir)?;
    let store = RsiStore::open(dir.join("rsi.db")).context("failed to open RSI store")?;
    match action {
        RsiAction::PromptSpec { .. } => unreachable!(),
        RsiAction::Status { last } => {
            let sc = store.scorecard(last)?;
            print!("{}", RsiStore::format_scorecard(&sc));
            if let Some(note) = store.recording_stopped_note(cfg.rsi_enabled) {
                println!("{note}");
            }
        }
        RsiAction::Export {
            out_path,
            limit,
            full,
        } => {
            let mut redactor = modesty_secrets::SecretVault::open_or_create_auto(&dir, None)
                .map(|v| v.redactor())
                .unwrap_or_else(|_| modesty_secrets::SecretRedactor::default_patterns());
            redactor.load_host_private_literals(&dir);
            if full {
                let (total, full_n) = store.export_full_trajectories_jsonl(
                    dir.join("sessions.db"),
                    &out_path,
                    limit,
                    &redactor,
                )?;
                println!(
                    "exported {total} zero-PII trajectories ({full_n} with full messages) -> {}",
                    out_path.display()
                );
            } else {
                let n = store.export_jsonl(&out_path, limit, &redactor)?;
                println!("exported {n} zero-PII traces -> {}", out_path.display());
            }
        }
        RsiAction::Train { execute, out_dir } => {
            let mut tcfg = RsiTrainConfig::default();
            if let Some(d) = out_dir {
                tcfg.out_dir = d;
            }
            let res = RsiStore::run_train(&tcfg, !execute)?;
            println!("{}", res.summary);
            println!("command: {}", res.command);
            if let Some(w) = res.winner_json {
                println!("winner: {}", serde_json::to_string_pretty(&w)?);
            }
        }
        RsiAction::Triage { dry_run, input } => {
            let rel = Path::new("scripts").join("coevolution_router.py");
            let Some(script) = find_in_repo(&rel) else {
                eprintln!(
                    "Co-evolution router script not found ({} under $MODESTY_REPO_DIR, the checkout this binary was built from, or ~/modesty).",
                    rel.display()
                );
                std::process::exit(1);
            };
            let mut cmd = std::process::Command::new(modesty_gateways::resolve_python_binary());
            cmd.arg(&script);
            if dry_run {
                cmd.arg("--dry-run");
            }
            if let Some(inp) = input {
                cmd.arg("--input").arg(inp);
            }
            let status = cmd
                .status()
                .with_context(|| format!("failed to run {}", script.display()))?;
            if !status.success() {
                anyhow::bail!("coevolution_router.py exited with {}", status);
            }
        }
        RsiAction::Synth {
            dry_run,
            full_export,
        } => {
            let rel = Path::new("scripts").join("rsi_eval_synth.py");
            let Some(script) = find_in_repo(&rel) else {
                anyhow::bail!("{} not found", rel.display());
            };
            let mut cmd = std::process::Command::new(modesty_gateways::resolve_python_binary());
            cmd.arg(&script);
            if dry_run {
                cmd.arg("--dry-run");
            }
            if let Some(fe) = full_export {
                cmd.arg("--full-export").arg(fe);
            }
            let status = cmd.status()?;
            if !status.success() {
                anyhow::bail!("rsi_eval_synth.py exited with {}", status);
            }
        }
        RsiAction::FastLoop {
            dry_run,
            live_eval,
            base_url,
            model,
        } => {
            let rel = Path::new("scripts").join("rsi_fast_loop.py");
            let Some(script) = find_in_repo(&rel) else {
                anyhow::bail!("{} not found", rel.display());
            };
            let (resolved_url, resolved_model) =
                resolve_fast_loop_defaults(&cfg, base_url.as_deref(), model.as_deref());
            let mut cmd = std::process::Command::new(modesty_gateways::resolve_python_binary());
            cmd.arg(&script)
                .arg("--base-url")
                .arg(resolved_url)
                .arg("--model")
                .arg(resolved_model);
            if dry_run {
                cmd.arg("--dry-run");
            }
            if live_eval {
                cmd.arg("--live-eval");
            }
            let status = cmd.status()?;
            if !status.success() {
                anyhow::bail!("rsi_fast_loop.py exited with {}", status);
            }
        }
    }
    Ok(())
}

fn cmd_audit(cli: &Cli, limit: usize, action: Option<AuditAction>) -> Result<()> {
    let cfg = load_config(cli)?;
    let dir = ModestyConfig::expand_path(&cfg.data_dir);
    let audit_path = dir.join("audit.db");
    if let Some(AuditAction::Verify { json }) = action {
        let report = if audit_path.exists() {
            let audit = AuditLog::open(&audit_path).context("failed to open audit log")?;
            audit.verify_chain()?
        } else {
            let audit = AuditLog::in_memory()?;
            audit.verify_chain()?
        };
        if json {
            println!("{}", serde_json::to_string_pretty(&report)?);
        } else {
            println!("Audit Chain Verification");
            println!(
                "  status:          {}",
                if report.ok { "OK" } else { "TAMPERED / BROKEN" }
            );
            println!("  total_records:   {}", report.total);
            println!("  verified_chain:  {}", report.verified);
            println!("  legacy_unhashed: {}", report.legacy_unhashed);
            println!("  head_hash:       {}", report.head_hash);
            if let Some(rowid) = report.broken_rowid {
                println!(
                    "  broken_row:      rowid={} id={}",
                    rowid,
                    report.broken_id.as_deref().unwrap_or("?")
                );
            }
            println!("  message:         {}", report.message);
        }
        if !report.ok {
            std::process::exit(1);
        }
        return Ok(());
    }

    if !audit_path.exists() {
        println!("(no audit records yet)");
        return Ok(());
    }
    let audit = AuditLog::open(&audit_path).context("failed to open audit log")?;
    let rows = audit.recent(limit)?;
    if rows.is_empty() {
        println!("(no audit records yet)");
    } else {
        for r in rows {
            println!(
                "{} [{}] {} ({}) {}",
                r.ts,
                r.decision,
                r.kind,
                if r.ok { "ok" } else { "err" },
                r.summary
            );
        }
    }
    Ok(())
}

/// One row of `modesty work list`. `path` is the stored copy of an attached file, when
/// one was kept; pieces written inline in a chat (pages, drawings) have none.
fn work_rows(data_dir: &std::path::Path, action: WorkAction) -> Result<Vec<serde_json::Value>> {
    let WorkAction::List {
        pinned,
        group,
        limit,
    } = action;
    let db = data_dir.join("sessions.db");
    if !db.is_file() {
        return Ok(Vec::new());
    }
    let store = modesty_core::SessionStore::open(&db)?;
    current_thread_rt()?.block_on(async {
        let (assets, _) = store
            .list_assets(modesty_core::AssetQuery {
                group,
                pinned: pinned.then_some(true),
                limit: limit.clamp(1, 200),
                ..Default::default()
            })
            .await?;
        let mut rows = Vec::with_capacity(assets.len());
        for a in assets {
            let path = if a.current.source == "file" && a.current.stored {
                match store.asset_content(&a.id, None).await? {
                    Some(modesty_core::AssetContent {
                        body: modesty_core::AssetBody::File(p),
                        ..
                    }) => Some(p.to_string_lossy().to_string()),
                    _ => None,
                }
            } else {
                None
            };
            rows.push(serde_json::json!({
                "id": a.id,
                "kind": a.kind,
                "group": a.group,
                "title": a.title,
                "pinned": a.pinned,
                "version": a.version_count,
                "chat": a.session_title,
                "updated_at": a.updated_at,
                "mime": a.current.mime,
                "path": path,
            }));
        }
        Ok(rows)
    })
}

fn cmd_work(cli: &Cli, action: WorkAction) -> Result<()> {
    let cfg = load_config(cli)?;
    let rows = work_rows(&ModestyConfig::expand_path(&cfg.data_dir), action)?;
    println!("{}", serde_json::to_string(&rows)?);
    Ok(())
}

fn cmd_orders(cli: &Cli, action: OrdersAction) -> Result<()> {
    let cfg = load_config(cli)?;
    anyhow::ensure!(
        cfg.extension_controls.proactivity_enabled,
        "proactivity disabled"
    );
    let dir = ModestyConfig::expand_path(&cfg.data_dir);
    match action {
        OrdersAction::Show { json } => {
            let loaded = modesty_core::OrdersFile::load_or_default(&dir, Some(&cfg.policy));
            let orders_md = modesty_core::orders::read_orders_md_capped(
                &modesty_core::orders::orders_md_path(&dir),
            );
            let firm_md = modesty_core::orders::read_orders_md_capped(
                &modesty_core::orders::firm_orders_md_path(&dir),
            );
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "data_dir": dir.to_string_lossy(),
                        "firm_orders_active": loaded.firm_orders_active,
                        "load_error": loaded.load_error,
                        "defaults": loaded.defaults,
                        "orders": loaded.orders,
                        "has_firm_orders_md": !firm_md.is_empty(),
                        "has_orders_md": !orders_md.is_empty(),
                    }))?
                );
            } else {
                println!("Modesty General Orders ({})", dir.display());
                if let Some(ref err) = loaded.load_error {
                    eprintln!("FAIL-CLOSED: {err}");
                }
                println!(
                    "  quiet_hours={}  daily_bg_cap={}  urgent_cap={}/hr  allow_tier2={}  firm_locked={}",
                    loaded.defaults.quiet_hours.as_deref().unwrap_or("none"),
                    loaded.defaults.max_daily_bg_loop_passes,
                    loaded.defaults.max_urgent_alerts_per_hour,
                    loaded.defaults.allow_tier2,
                    loaded.firm_orders_active,
                );
                if !orders_md.is_empty() {
                    println!("\n{}", orders_md);
                } else {
                    println!("\n(no ORDERS.md yet — run `modesty orders init`)");
                }
                if !loaded.orders.is_empty() {
                    println!("\nOperational Standing Orders:");
                    for o in &loaded.orders {
                        println!(
                            "  - {:<24} tier={} {:<16} {:<18} enabled={}{}",
                            o.id,
                            o.max_tier,
                            o.trigger,
                            o.delivery.as_str(),
                            o.enabled,
                            if o.firm_locked { " [firm]" } else { "" }
                        );
                    }
                }
            }
            Ok(())
        }
        OrdersAction::Init => {
            std::fs::create_dir_all(&dir)?;
            let md_path = modesty_core::orders::orders_md_path(&dir);
            let toml_path = modesty_core::orders::standing_orders_toml_path(&dir);
            let mut created_md = false;
            let mut created_toml = false;
            if !md_path.exists() {
                modesty_core::orders::write_text_atomic(&md_path, modesty_core::DEFAULT_ORDERS_MD)?;
                created_md = true;
            }
            if !toml_path.exists() {
                modesty_core::orders::write_text_atomic(
                    &toml_path,
                    modesty_core::DEFAULT_STANDING_ORDERS_TOML,
                )?;
                created_toml = true;
            }
            println!(
                "Orders initialized in {} (ORDERS.md created={}, standing-orders.toml created={})",
                dir.display(),
                created_md,
                created_toml
            );
            Ok(())
        }
    }
}

async fn cmd_watch(cli: &Cli, action: WatchAction) -> Result<()> {
    anyhow::ensure!(
        load_config(cli)?.extension_controls.proactivity_enabled,
        "proactivity disabled"
    );
    let (runtime, _dir) = build_runtime(cli, PluginLoad::Skip).await?;
    match action {
        WatchAction::Status { json } => {
            let snap = runtime.watch_telemetry_snapshot();
            if json {
                println!("{}", serde_json::to_string_pretty(&snap)?);
            } else {
                println!("Modesty Watchstander Status:");
                println!(
                    "  last_tick={}  outcome={}",
                    snap.last_tick_at.as_deref().unwrap_or("never"),
                    snap.last_tick_outcome
                );
                println!(
                    "  bg_loop_passes={}/{}  ticks_today={}  silent={}  thermal_defers={}  interactive_defers={}",
                    snap.bg_loop_passes_used,
                    snap.bg_loop_passes_cap,
                    snap.ticks_run_today,
                    snap.silent_ticks_today,
                    snap.thermal_defers_today,
                    snap.interactive_defers_today
                );
                println!(
                    "  active_orders={}  allow_tier2={}  quiet_hours={} (active={})",
                    snap.active_orders_count,
                    snap.allow_tier2,
                    snap.quiet_hours.as_deref().unwrap_or("none"),
                    snap.quiet_hours_active
                );
                if let Some(ref err) = snap.orders_load_error {
                    eprintln!("  FAIL-CLOSED: {err}");
                }
            }
            Ok(())
        }
        WatchAction::Tick {
            dry_run,
            order,
            json,
        } => {
            let report = runtime
                .run_watch_tick(modesty_core::WatchTickOptions {
                    dry_run,
                    force_order_id: order,
                    max_temp_c: None,
                    skip_backend_probe: false,
                })
                .await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else if report.silent {
                println!("[SILENT] {} — {}", report.outcome, report.detail);
            } else {
                println!("[{}] {}", report.outcome, report.detail);
            }
            Ok(())
        }
    }
}

fn cmd_scope(cli: &Cli, action: ScopeAction) -> Result<()> {
    let cfg = load_config(cli)?;
    let dir = ModestyConfig::expand_path(&cfg.data_dir);
    let scopes = ScopesFile::load_or_default(&dir);
    if let Some(e) = &scopes.load_error {
        eprintln!("error: {e}");
        eprintln!("(showing built-in scopes only; tool access is blocked until it is fixed)");
    }
    match action {
        ScopeAction::List { json } => {
            let list = scopes.list();
            if json {
                println!("{}", serde_json::to_string_pretty(&list)?);
            } else {
                println!(
                    "{:<14} {:<20} {:<14} ROOTS",
                    "SCOPE", "HINDSIGHT_BANK", "NO_RSI_EXPORT"
                );
                for s in list {
                    let roots = if s.allowed_roots.is_empty() {
                        "(none / default)".to_string()
                    } else {
                        s.allowed_roots.join(", ")
                    };
                    println!(
                        "{:<14} {:<20} {:<14} {}",
                        s.name, s.hindsight_bank, s.no_rsi_export, roots
                    );
                }
            }
        }
    }
    Ok(())
}

/// Pick the most recently used session that has checkpoint refs.
/// Prefers sessions.db recency (updated_at DESC, strictly read-only) when
/// the store exists; otherwise falls back to the checkpoint manager's own
/// recency heuristic (max turn id per session).
fn most_recent_checkpoint_session(mgr: &CheckpointManager, cfg: &ModestyConfig) -> Option<String> {
    let db_path = ModestyConfig::expand_path(&cfg.data_dir).join("sessions.db");
    if db_path.exists() {
        if let Ok(store) = modesty_core::store::SessionStore::open(&db_path) {
            if let Ok(rt) = current_thread_rt() {
                if let Ok(db_sessions) = rt.block_on(store.list_sessions()) {
                    let with_checkpoints: std::collections::HashSet<String> = mgr
                        .list_sessions()
                        .unwrap_or_default()
                        .into_iter()
                        .collect();
                    for s in db_sessions {
                        let sanitized = CheckpointManager::sanitize_ref_component(&s.id);
                        if with_checkpoints.contains(&sanitized) {
                            return Some(sanitized);
                        }
                    }
                }
            }
        }
    }
    mgr.list_sessions().ok().and_then(|v| v.into_iter().next())
}

fn cmd_checkpoint(cli: &Cli, action: Option<CheckpointAction>) -> Result<()> {
    let cfg = load_config(cli)?;
    let mgr = CheckpointManager::new(PathBuf::from(&cfg.cwd));
    match action {
        // Bare `modesty checkpoint`: list the most recent session's checkpoints.
        // Recency prefers sessions.db (updated_at DESC, strictly read-only) when
        // the store exists; otherwise falls back to the checkpoint manager's
        // own recency heuristic (max turn id per session).
        None => {
            let session = most_recent_checkpoint_session(&mgr, &cfg);
            match session {
                Some(session) => {
                    let items = mgr.list_checkpoints(&session)?;
                    if items.is_empty() {
                        println!("(no checkpoints for session '{session}')");
                    } else {
                        println!("session: {session}");
                        println!("{:<28} {:<12} REF", "TURN_ID", "TREE");
                        for cp in items {
                            let end = cp.tree_hash.floor_char_boundary(cp.tree_hash.len().min(10));
                            let short = &cp.tree_hash[..end];
                            println!("{:<28} {:<12} {}", cp.turn_id, short, cp.ref_name);
                        }
                    }
                }
                None => println!("(no checkpoints yet — run a turn first, or use `modesty checkpoint list <session>`)"),
            }
        }
        Some(CheckpointAction::List { session, json }) => {
            let items = mgr.list_checkpoints(&session)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&items)?);
            } else if items.is_empty() {
                println!("(no checkpoints for session '{session}')");
            } else {
                println!("{:<28} {:<12} REF", "TURN_ID", "TREE");
                for cp in items {
                    let end = cp.tree_hash.floor_char_boundary(cp.tree_hash.len().min(10));
                    let short = &cp.tree_hash[..end];
                    println!("{:<28} {:<12} {}", cp.turn_id, short, cp.ref_name);
                }
            }
        }
        Some(CheckpointAction::Restore { session, turn }) => {
            let data_dir = ModestyConfig::expand_path(&cfg.data_dir);
            std::fs::create_dir_all(&data_dir)?;
            let pw = passphrase(cli);
            let vault = SecretVault::open_or_create_auto(&data_dir, pw.as_deref())
                .context("failed to open secrets vault")?;
            let runtime = ModestyRuntime::init_with_passphrase(cfg, vault, pw)?;
            let res = runtime.restore_checkpoint(&session, &turn)?;
            println!("{}", res.message);
            if let Some(ref backup) = res.backup_ref {
                println!("  safety_backup: {backup}");
            }
            println!("  tree_hash:     {}", res.tree_hash);
        }
    }
    Ok(())
}

/// Durable long-running jobs (modesty_core::jobs). Pure synchronous path:
/// opens only <data-dir>/jobs.db and never builds the runtime, so it is
/// safe to run while the gateway is up. Job workdir: <data-dir>/job-work.
fn cmd_jobs(cli: &Cli, action: JobsAction) -> Result<()> {
    use modesty_core::jobs::*;
    let cfg = load_config(cli)?;
    let data_dir = ModestyConfig::expand_path(&cfg.data_dir);
    std::fs::create_dir_all(&data_dir).context("failed to create modesty data dir")?;
    let store = std::sync::Arc::new(JobStore::open(&data_dir.join("jobs.db"))?);
    let workdir = data_dir.join("job-work");
    let system = Actor::new("modesty-cli", ActorRole::System);
    let human = Actor::new("operator", ActorRole::Human);
    let print = |v: serde_json::Value| -> Result<()> {
        println!("{}", serde_json::to_string_pretty(&v)?);
        Ok(())
    };
    let build_runtime_effector = || -> Result<(tokio::runtime::Runtime, modesty_core::RuntimeMilestoneEffector)> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .context("failed to start runtime for jobs milestone effector")?;
        let basalt = modesty_core::BasaltClient::new(&cfg);
        let model = rt.block_on(find_model_for(&cfg, &basalt));
        let eff = modesty_core::RuntimeMilestoneEffector::new(
            std::sync::Arc::clone(&store),
            basalt,
            model,
            cfg.thinking_level,
            rt.handle().clone(),
        );
        Ok((rt, eff))
    };
    let current_pin =
        probe_status_pin(&cfg.base_url, env!("CARGO_PKG_VERSION")).unwrap_or_else(|_| {
            let model = if cfg.model.trim().is_empty() {
                "inkling2-mini-rsi-v7"
            } else {
                cfg.model.as_str()
            };
            VersionPin::current(
                env!("CARGO_PKG_VERSION"),
                model,
                "core6-18/passes3",
                "nvfp4",
            )
        });
    match action {
        JobsAction::Create { plan } => {
            let text = std::fs::read_to_string(&plan)
                .with_context(|| format!("failed to read plan {}", plan.display()))?;
            let plan: JobPlan = serde_json::from_str(&text).context("plan is not valid JSON")?;
            let job_id = store.create_job(&plan, &system)?;
            print(serde_json::json!({ "job_id": job_id }))
        }
        JobsAction::Run { job_id } => {
            let (_rt, effector) = build_runtime_effector()?;
            let opts = RunOptions::new(unique_owner("modesty-cli"), workdir);
            let outcome = run_job(&store, &job_id, &effector, &opts)?;
            print(serde_json::to_value(&outcome)?)
        }
        JobsAction::Resume {
            job_id,
            accept_new_version,
        } => {
            let (_rt, effector) = build_runtime_effector()?;
            let opts = ResumeOptions {
                run: RunOptions::new(unique_owner("modesty-cli"), workdir),
                data_dir: data_dir.clone(),
                current_pin,
                accept_new_version,
            };
            let outcome = resume_job(&store, &job_id, &effector, &opts)?;
            print(serde_json::to_value(&outcome)?)
        }
        JobsAction::Status { job_id } => print(serde_json::to_value(store.get_state(&job_id)?)?),
        JobsAction::List => print(serde_json::to_value(list_jobs(&store)?)?),
        JobsAction::Approve { job_id, step } => {
            approve_step(&store, &job_id, &step, &human)?;
            print(serde_json::json!({ "ok": true }))
        }
        JobsAction::Deny { job_id, step } => {
            deny_step(&store, &job_id, &step, &human)?;
            print(serde_json::json!({ "ok": true }))
        }
        JobsAction::Control { job_id, value } => {
            let control = Control::parse(&value).ok_or_else(|| {
                anyhow::anyhow!("unknown control '{value}' (run|pause|stop|kill)")
            })?;
            set_control(&store, &job_id, &human, control)?;
            print(serde_json::json!({ "ok": true }))
        }
        JobsAction::Verify { job_id } => {
            let verifier = Actor::new("verifier", ActorRole::Verifier);
            let passes = verify_job(&store, &job_id, &verifier, &workdir)?;
            print(serde_json::json!({ "passes": passes }))
        }
        JobsAction::Tick => {
            let (_rt, effector) = build_runtime_effector()?;
            let opts = ResumeOptions {
                run: RunOptions::new(unique_owner("scheduler"), workdir),
                data_dir: data_dir.clone(),
                current_pin,
                accept_new_version: false,
            };
            let report = scheduler_tick(&store, "modesty-cli", &effector, &opts)?;
            print(serde_json::to_value(&report)?)
        }
        JobsAction::Reports { job_id } => {
            print(serde_json::to_value(collect_reports(&store, &job_id)?)?)
        }
    }
}

/// Places a Modesty checkout may live, in priority order: `$MODESTY_REPO_DIR`,
/// the checkout this binary was built in (`<repo>/target/<profile>/modesty`),
/// then `~/modesty`.
fn repo_dir_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(repo) = std::env::var("MODESTY_REPO_DIR") {
        let trimmed = repo.trim();
        if !trimmed.is_empty() {
            out.push(PathBuf::from(trimmed));
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(repo) = exe
            .ancestors()
            .skip(1)
            .find(|dir| dir.join("Cargo.toml").is_file() && dir.join("crates").is_dir())
        {
            out.push(repo.to_path_buf());
        }
    }
    if let Some(home) = dirs::home_dir() {
        out.push(home.join("modesty"));
    }
    out
}

/// First existing `<repo>/<rel>` across [`repo_dir_candidates`].
fn find_in_repo(rel: &Path) -> Option<PathBuf> {
    repo_dir_candidates()
        .into_iter()
        .map(|repo| repo.join(rel))
        .find(|p| p.exists())
}

/// The program that starts the desktop app from `desktop_dir`. Unix runs
/// `launch.sh` (sandbox and glass flags). Windows cannot exec a shell
/// script, so it starts Electron directly, as the Start-menu shortcut does.
fn desktop_launch_command(desktop_dir: &Path) -> Option<std::process::Command> {
    let bin_name = if cfg!(windows) {
        "modesty-desktop.exe"
    } else {
        "modesty-desktop"
    };
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join(bin_name);
            if sibling.is_file() {
                let mut cmd = std::process::Command::new(sibling);
                cmd.env("MODESTY_DESKTOP_DIR", desktop_dir);
                return Some(cmd);
            }
        }
    }
    if cfg!(windows) {
        let mut cmd = std::process::Command::new(bin_name);
        cmd.env("MODESTY_DESKTOP_DIR", desktop_dir);
        Some(cmd)
    } else {
        let script = desktop_dir.join("launch.sh");
        script.is_file().then(|| std::process::Command::new(script))
    }
}

fn desktop_dir_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(raw) = std::env::var("MODESTY_DESKTOP_DIR") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            out.push(PathBuf::from(trimmed));
        }
    }
    if let Ok(raw) = std::env::var("MODESTY_DATA_DIR") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            out.push(PathBuf::from(trimmed).join("desktop"));
        }
    }
    if let Some(home) = dirs::home_dir() {
        out.push(home.join(".modesty").join("desktop"));
    }
    for repo in repo_dir_candidates() {
        out.push(repo.join("desktop"));
    }
    out
}

fn cmd_ui(args: &[String]) -> Result<()> {
    let Some((desktop_dir, mut cmd)) = desktop_dir_candidates()
        .into_iter()
        .filter(|dir| dir.join("renderer/index.html").is_file() || dir.join("launch.sh").is_file())
        .find_map(|dir| desktop_launch_command(&dir).map(|cmd| (dir, cmd)))
    else {
        let what = if cfg!(windows) {
            "modesty-desktop.exe and desktop/renderer/index.html"
        } else {
            "modesty-desktop (or desktop/launch.sh)"
        };
        anyhow::bail!(
            "Modesty desktop launcher not found: looked for {what} under $MODESTY_DESKTOP_DIR, ~/.modesty/desktop, $MODESTY_REPO_DIR, and ~/modesty/desktop"
        );
    };
    let launcher = PathBuf::from(cmd.get_program());

    let child = cmd
        .current_dir(&desktop_dir)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .with_context(|| format!("failed to spawn {}", launcher.display()))?;
    println!(
        "Launched Sovereign Studio UI (pid={}) via {}",
        child.id(),
        launcher.display()
    );
    Ok(())
}

async fn cmd_plugins(runtime: &Arc<ModestyRuntime>) -> Result<()> {
    let reg = runtime.plugins.lock().await;
    let statuses = reg.plugin_statuses();
    println!("Plugins & Connectors ({}):", statuses.len());
    for st in statuses {
        let m = &st.manifest;
        let state = if st.connected {
            format!("connected ({}R/{}W)", st.read_only_count, st.write_count)
        } else if !m.enabled {
            "disabled".to_string()
        } else if let Some(err) = &st.last_error {
            format!("error: {err}")
        } else {
            "disconnected".to_string()
        };
        println!(
            "  {} [{:?}] {} scopes={:?}",
            m.name, m.transport, state, m.secret_scopes
        );
    }
    let tools = reg.list_tools();
    println!("Active MCP tools ({}):", tools.len());
    for t in tools {
        let tag = if t.read_only { "[R]" } else { "[W]" };
        println!("  {} {} — {}", tag, t.qualified_name, t.description);
    }
    Ok(())
}

fn tui_rt() -> Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .context("failed to build TUI async runtime")
}

fn current_thread_rt() -> Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("failed to build async runtime")
}

/// The message std's print macros panic with once nobody reads our output any more.
fn is_closed_pipe_panic(message: &str) -> bool {
    message.starts_with("failed printing to std")
        // Unix, then Windows: "the pipe is being closed" and "the pipe has been ended".
        && ["Broken pipe", "(os error 232)", "(os error 109)"]
            .iter()
            .any(|cause| message.contains(cause))
}

/// `modesty status | head -1` stops reading early. End there as other tools do, instead of
/// aborting with a core dump.
fn end_quietly_when_the_reader_is_gone() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let message = info.payload().downcast_ref::<String>();
        if message.is_some_and(|m| is_closed_pipe_panic(m)) {
            // 128 + SIGPIPE. Not 0: a service that dies this way must still be restarted.
            std::process::exit(141);
        }
        default(info);
    }));
}

fn main() -> Result<()> {
    end_quietly_when_the_reader_is_gone();
    // Multicall dispatch: invoking via `modesty-jobs` symlink or `modesty jobs --db ...`
    // runs the durable jobs worker CLI without building a separate binary.
    let raw_args: Vec<String> = std::env::args().collect();
    if let Some(arg0) = raw_args.first() {
        let stem = Path::new(arg0)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        if stem.eq_ignore_ascii_case("modesty-jobs") {
            let slice = if raw_args.get(1).map(String::as_str) == Some("jobs") {
                &raw_args[2..]
            } else {
                &raw_args[1..]
            };
            return jobs_worker::run_from_args(slice);
        }
    }
    if raw_args.get(1).map(String::as_str) == Some("jobs")
        && raw_args.iter().skip(2).any(|a| a == "--db")
    {
        return jobs_worker::run_from_args(&raw_args[2..]);
    }

    if raw_args.get(1).map(String::as_str) == Some(modesty_core::ENGINE_GUARD_COMMAND) {
        std::process::exit(modesty_core::run_engine_guard(&raw_args[2..])?);
    }
    if raw_args.get(1).map(String::as_str) == Some(modesty_core::pdf::PDF_TEXT_COMMAND) {
        std::process::exit(modesty_core::pdf::run_pdf_text());
    }
    if let Ok(program) = std::env::current_exe() {
        modesty_core::set_engine_guard_program(program);
    }

    let cli = Cli::parse();

    // Pure synchronous subcommands: zero Tokio threads, zero TLS/plugin overhead
    match cli.command.clone() {
        Some(Command::Personas) => return cmd_personas(),
        Some(Command::Secret { action }) => return cmd_secret(&cli, action),
        Some(Command::Rsi { action }) => return cmd_rsi(&cli, action),
        Some(Command::Audit { limit, action }) => return cmd_audit(&cli, limit, action),
        Some(Command::Scope { action }) => return cmd_scope(&cli, action),
        Some(Command::Checkpoint { action }) => return cmd_checkpoint(&cli, action),
        Some(Command::Jobs { action }) => return cmd_jobs(&cli, action),
        Some(Command::Orders { action }) => return cmd_orders(&cli, action),
        Some(Command::Work { action }) => return cmd_work(&cli, action),
        Some(Command::Ui { args }) => return cmd_ui(&args),
        Some(Command::Update {
            force,
            check,
            repo,
            dest,
            skip_smoke,
            no_desktop,
            json,
            action,
        }) => {
            let cfg = load_config(&cli)?;
            return match action {
                Some(act) => tui_rt()?.block_on(update::run_update_cmd(&cfg, act)),
                None => tui_rt()?.block_on(update::run_github_update_cli(
                    &cfg,
                    update::GithubUpdateCliOpts {
                        repo_override: repo,
                        dest,
                        force,
                        check_only: check,
                        skip_smoke,
                        include_desktop: !no_desktop,
                        as_json: json,
                    },
                )),
            };
        }
        Some(Command::Sites { action }) => {
            let cfg = load_config(&cli)?;
            return tui_rt()?.block_on(sites::run_sites_cmd(&cfg, action));
        }
        Some(Command::Pro(args)) => {
            return tui_rt()?.block_on(pro::run_pro_command(args));
        }
        Some(Command::Portable {
            dir,
            base_url,
            desktop,
            binary,
        }) => {
            return cmd_portable(dir, base_url.as_deref(), desktop, binary.as_deref());
        }
        _ => {}
    }

    init_logging();

    match cli.command.clone() {
        None => tui_rt()?.block_on(async {
            let (runtime, _dir) = build_runtime(&cli, PluginLoad::Background).await?;
            run_tui_with_engine(runtime, None).await
        }),
        Some(Command::Tui { session }) => tui_rt()?.block_on(async {
            let (runtime, _dir) = build_runtime(&cli, PluginLoad::Background).await?;
            run_tui_with_engine(runtime, session).await
        }),
        Some(Command::Ask {
            prompt,
            session,
            show_thinking,
            no_plugins,
        }) => tui_rt()?.block_on(cmd_ask(&cli, prompt, session, show_thinking, no_plugins)),
        Some(Command::Serve { bind, telegram }) => {
            let workers = std::thread::available_parallelism()
                .map(|n| n.get().clamp(4, 8))
                .unwrap_or(4);
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(workers)
                .enable_all()
                .build()
                .context("failed to build server runtime")?;
            rt.block_on(async {
                // Start MCP plugins in background so HTTP binds and passes health check immediately
                let (runtime, _dir) = build_runtime(&cli, PluginLoad::Background).await?;
                let bind_addr = bind.unwrap_or_else(|| runtime.config.bind_addr.clone());
                if telegram {
                    // Telegram is started by serve_web's autostart (single gateway loop).
                    // Just warn here if no token is available at all.
                    let has_token = {
                        let v = runtime.vault.read().await;
                        v.get_unscoped("telegram", "bot_token").is_some()
                    } || std::env::var("TELEGRAM_BOT_TOKEN").is_ok();
                    if !has_token {
                        eprintln!(
                            "warning: no telegram bot token (set via `modesty secret set telegram bot_token ...` or TELEGRAM_BOT_TOKEN)"
                        );
                    }
                }
                serve_web(runtime, &bind_addr).await
            })
        }
        Some(Command::Status) => current_thread_rt()?.block_on(cmd_status(&cli)),
        Some(Command::Models) => current_thread_rt()?.block_on(cmd_models(&cli)),
        Some(Command::Setup(args)) => current_thread_rt()?.block_on(async {
            let cfg = load_config(&cli)?;
            setup::run_setup_cmd(&cfg, args, passphrase(&cli)).await
        }),
        Some(Command::BrowserMcp) => {
            let cfg = load_config(&cli)?;
            let data_dir = ModestyConfig::expand_path(&cfg.data_dir);
            current_thread_rt()?.block_on(modesty_browser::serve_stdio(data_dir))
        }
        Some(Command::Plugins) => current_thread_rt()?.block_on(async {
            let (runtime, _dir) = build_runtime(&cli, PluginLoad::WaitForAll).await?;
            cmd_plugins(&runtime).await
        }),
        Some(Command::Watch { action }) => current_thread_rt()?.block_on(cmd_watch(&cli, action)),
        Some(
            Command::Personas
            | Command::Secret { .. }
            | Command::Rsi { .. }
            | Command::Audit { .. }
            | Command::Scope { .. }
            | Command::Checkpoint { .. }
            | Command::Jobs { .. }
            | Command::Orders { .. }
            | Command::Work { .. }
            | Command::Ui { .. }
            | Command::Update { .. }
            | Command::Sites { .. }
            | Command::Pro(_)
            | Command::Portable { .. },
        ) => {
            unreachable!()
        }
    }
}

#[cfg(test)]
mod tests;
