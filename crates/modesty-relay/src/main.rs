use std::collections::HashSet;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use clap::Parser;
use modesty_peer::is_valid_peer_id_shape;
use modesty_relay::{
    build_router, show_reports, spawn_sweeper, RelayConfig, RelayState, RelayStore,
};
use tokio::net::TcpListener;

#[derive(Debug, Parser)]
#[command(
    name = "modesty-relay",
    version,
    about = "Zero-knowledge encrypted mailbox relay for Modesty peer-to-peer messaging"
)]
struct Cli {
    /// Socket address to bind the HTTP/SSE server to (env: RELAY_BIND)
    #[arg(long, default_value = "127.0.0.1:8795")]
    bind: String,

    /// Path to the SQLite WAL mailbox database (env: RELAY_DB)
    #[arg(long, default_value = "./relay.db")]
    db: PathBuf,

    /// Public hostname used in relay challenge-response auth signatures (env: RELAY_PUBLIC_HOST)
    #[arg(long, default_value = "localhost")]
    public_host: String,

    /// Optional comma-separated list of allowed peer_ids for private/firm relays (env: RELAY_ALLOWED_PEERS)
    #[arg(long)]
    allowed_peers: Option<String>,

    /// Maximum POST /v1/envelopes requests per minute per client IP
    #[arg(long, default_value_t = 30)]
    rate_limit: u32,

    /// Optional directory serving self-hosted Modesty app & server updates (env: RELAY_UPDATES_DIR)
    #[arg(long)]
    updates_dir: Option<PathBuf>,

    /// Optional comma-separated trusted reverse-proxy IPs whose CF-Connecting-IP / X-Forwarded-For headers are honored (env: RELAY_TRUSTED_PROXIES)
    #[arg(long)]
    trusted_proxies: Option<String>,

    /// Print what people reported, then stop. Works while the relay runs.
    #[arg(long)]
    show_reports: bool,

    /// Delete the report with this number, then stop
    #[arg(long, value_name = "NUMBER")]
    forget_report: Option<i64>,

    /// Take nothing more from this person and bring them nothing more, then stop. Works while
    /// the relay runs, and `--let-in` undoes it
    #[arg(long, value_name = "PEER_ID")]
    shut_out: Option<String>,

    /// Let somebody in again who was shut out, then stop
    #[arg(long, value_name = "PEER_ID", conflicts_with = "shut_out")]
    let_in: Option<String>,

    /// Print who is shut out, then stop
    #[arg(long)]
    show_shut_out: bool,
}

/// What is done to the database by hand. `false` when nothing of it was asked for.
fn run_by_hand(cli: &Cli, db_path: &Path) -> Result<bool> {
    let asked = cli.show_reports
        || cli.show_shut_out
        || cli.forget_report.is_some()
        || cli.shut_out.is_some()
        || cli.let_in.is_some();
    if !asked {
        return Ok(false);
    }
    anyhow::ensure!(db_path.exists(), "no database at {}", db_path.display());
    let store = RelayStore::open(db_path)?;
    if let Some(id) = cli.forget_report {
        anyhow::ensure!(store.forget_report(id)?, "there is no report {id}");
        println!("Report {id} is deleted.");
    }
    if let Some(who) = &cli.shut_out {
        anyhow::ensure!(
            is_valid_peer_id_shape(who),
            "that is not an id; it starts with m1_ and stands in the report"
        );
        if store.shut_out(who, chrono::Utc::now().timestamp())? {
            println!("{who} is shut out.");
        } else {
            println!("{who} was shut out already.");
        }
        println!(
            "Nobody on this relay gets anything from them, and they get nothing. The links to \
             their teams do not work, and those teams stand still. Their own Modesty goes on \
             working for them. With a new identity they are a stranger, who needs a new \
             invitation. To undo it: --let-in {who}"
        );
    }
    if let Some(who) = &cli.let_in {
        anyhow::ensure!(store.let_in(who)?, "{who} is not shut out");
        println!("{who} is let in again. What still waits from them arrives within an hour.");
    }
    if cli.show_reports {
        print!("{}", show_reports(&store)?);
    }
    if cli.show_shut_out {
        let all = store.all_shut_out()?;
        if all.is_empty() {
            println!("Nobody is shut out.");
        }
        for (who, since) in all {
            let since = chrono::DateTime::from_timestamp(since, 0).unwrap_or_default();
            println!("{who} since {}", since.format("%Y-%m-%d %H:%M UTC"));
        }
    }
    Ok(true)
}

fn resolve_arg_or_env(cli_val: String, default_val: &str, env_key: &str) -> String {
    if cli_val != default_val {
        return cli_val;
    }
    match std::env::var(env_key) {
        Ok(v) if !v.trim().is_empty() => v.trim().to_string(),
        _ => cli_val,
    }
}

fn parse_trusted_proxies(raw: Option<String>) -> Result<HashSet<IpAddr>> {
    let Some(raw) = raw.or_else(|| std::env::var("RELAY_TRUSTED_PROXIES").ok()) else {
        return Ok(HashSet::new());
    };
    let mut set = HashSet::new();
    for entry in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let ip: IpAddr = entry
            .parse()
            .with_context(|| format!("invalid trusted proxy IP '{entry}'"))?;
        set.insert(ip);
    }
    Ok(set)
}

fn parse_allowed_peers(raw: Option<String>) -> Option<HashSet<String>> {
    let raw = raw.or_else(|| std::env::var("RELAY_ALLOWED_PEERS").ok())?;
    let set: HashSet<String> = raw
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect();
    if set.is_empty() {
        None
    } else {
        Some(set)
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    let db_path = if cli.db == Path::new("./relay.db") {
        match std::env::var("RELAY_DB") {
            Ok(v) if !v.trim().is_empty() => PathBuf::from(v.trim()),
            _ => cli.db.clone(),
        }
    } else {
        cli.db.clone()
    };

    if run_by_hand(&cli, &db_path)? {
        return Ok(());
    }

    let bind_raw = resolve_arg_or_env(cli.bind, "127.0.0.1:8795", "RELAY_BIND");
    let bind_addr: SocketAddr = bind_raw
        .parse()
        .with_context(|| format!("invalid bind address '{bind_raw}'"))?;

    let public_host = resolve_arg_or_env(cli.public_host, "localhost", "RELAY_PUBLIC_HOST");
    let allowed_peers = parse_allowed_peers(cli.allowed_peers);
    let trusted_proxies = parse_trusted_proxies(cli.trusted_proxies)?;
    let updates_dir = cli.updates_dir.or_else(|| {
        std::env::var("RELAY_UPDATES_DIR")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    });

    let config = RelayConfig {
        bind_addr,
        db_path,
        public_host,
        rate_limit_per_min: cli.rate_limit,
        trusted_proxies,
        allowed_peers,
        updates_dir,
        ..RelayConfig::default()
    };

    let state = Arc::new(RelayState::open(config)?);
    let _sweeper = spawn_sweeper(Arc::clone(&state));

    let app = build_router(Arc::clone(&state));
    let listener = TcpListener::bind(state.config.bind_addr)
        .await
        .with_context(|| format!("bind TCP listener on {}", state.config.bind_addr))?;

    eprintln!(
        "modesty-relay v{} listening on {} (public_host={}, db={})",
        env!("CARGO_PKG_VERSION"),
        listener.local_addr()?,
        state.config.public_host,
        state.config.db_path.display()
    );

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
    .context("serve modesty-relay HTTP/SSE server")?;

    Ok(())
}
