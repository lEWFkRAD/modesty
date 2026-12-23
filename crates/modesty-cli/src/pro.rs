//! `modesty pro` CLI commands for Modesty Pro hosting & billing lifecycle (MOD-1143 / MOD-1147).

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{anyhow, Result};
use chrono::Utc;
use clap::{Args, Subcommand};
use modesty_gateways::pro_billing::{
    build_stripe_signature_header, ProBillingConfig, ProBillingManager, ProSignupRequest,
};
use modesty_gateways::pro_hosting::{
    CloudflarePlatformsTunnelProvisioner, DeprovisionPolicy, LocalTestTunnelProvisioner,
    ProHostManager, ProProcessDriver, ProTunnelProvisioner, ProvisionCustomerRequest,
};

#[derive(Clone, Args)]
pub struct ProArgs {
    /// Root directory storing Pro customer directories, registry.json, billing.json, and archives
    #[arg(long, default_value = "/srv/modesty/pro")]
    pub root: PathBuf,
    /// Use local loopback tunnel adapter instead of Cloudflare Tunnels for Platforms
    #[arg(long)]
    pub local_test: bool,
    /// Manage customer gateways with systemd (`modesty-pro@<id>.service`) instead of direct child binary
    #[arg(long)]
    pub systemd: bool,
    /// Use `systemctl --user` when `--systemd` is enabled
    #[arg(long)]
    pub user_systemd: bool,
    /// Emit machine-readable JSON
    #[arg(long)]
    pub json: bool,
    #[command(subcommand)]
    pub action: ProAction,
}

#[derive(Clone, Subcommand)]
pub enum ProAction {
    /// Provision a new isolated Pro customer gateway from a clean template
    Provision {
        #[arg(long)]
        customer_id: String,
        #[arg(long)]
        display_name: String,
        #[arg(long)]
        email: Option<String>,
        #[arg(long)]
        base_url: Option<String>,
        #[arg(long)]
        model: Option<String>,
    },
    /// Start a provisioned customer gateway
    Start { customer_id: String },
    /// Stop a running customer gateway without deleting data
    Stop { customer_id: String },
    /// Restart a customer gateway
    Restart { customer_id: String },
    /// Pause a customer gateway (e.g. failed payment) while preserving all data and vault
    Pause {
        customer_id: String,
        #[arg(long, default_value = "payment_failed")]
        reason: String,
    },
    /// Resume a paused customer gateway
    Resume { customer_id: String },
    /// Probe `/api/health` on a customer's hosted gateway
    Health { customer_id: String },
    /// Deprovision a customer gateway, export encrypted archive, and schedule 30-day purge
    Deprovision {
        customer_id: String,
        #[arg(long, default_value_t = 30)]
        retention_days: i64,
        /// Skip encrypted archive export (only when explicitly requested)
        #[arg(long)]
        no_export: bool,
    },
    /// Purge encrypted archives whose retention period has elapsed
    PurgeExpired,
    /// List all provisioned Pro customer gateways
    List,
    /// Billing lifecycle operations (MOD-1147)
    Billing {
        #[command(subcommand)]
        action: ProBillingAction,
    },
}

#[derive(Clone, Subcommand)]
pub enum ProBillingAction {
    /// Inspect billing account status and customer notices
    Status { customer_id: String },
    /// Run a complete offline Stripe-signed test lifecycle (signup -> provision -> pause -> resume -> cancel)
    SimulateLifecycle {
        #[arg(long, default_value = "test-customer")]
        customer_id: String,
        #[arg(long, default_value = "Test Pro Customer")]
        display_name: String,
        #[arg(long, default_value = "test@example.com")]
        email: String,
    },
}

fn build_manager(args: &ProArgs, unmanaged: bool) -> Result<ProHostManager> {
    let tunnel: Arc<dyn ProTunnelProvisioner> = if args.local_test {
        Arc::new(LocalTestTunnelProvisioner::default())
    } else {
        Arc::new(CloudflarePlatformsTunnelProvisioner::from_env())
    };
    let driver = if unmanaged {
        ProProcessDriver::Unmanaged
    } else if args.systemd {
        ProProcessDriver::Systemd {
            user_scope: args.user_systemd,
        }
    } else {
        let bin = std::env::current_exe()?;
        ProProcessDriver::DirectBinary { binary_path: bin }
    };
    Ok(ProHostManager::new(args.root.clone(), tunnel, driver))
}

pub async fn run_pro_command(args: ProArgs) -> Result<()> {
    match args.action.clone() {
        ProAction::Provision {
            customer_id,
            display_name,
            email,
            base_url,
            model,
        } => {
            let mgr = build_manager(&args, false)?;
            let rec = mgr.provision(ProvisionCustomerRequest {
                customer_id,
                display_name,
                email,
                base_url,
                model,
                hindsight_url: Some(String::new()),
                tunnel_kind: None,
            })?;
            if args.json {
                println!("{}", serde_json::to_string_pretty(&rec)?);
            } else {
                println!("Provisioned Modesty Pro gateway:");
                println!("  customer_id:    {}", rec.customer_id);
                println!("  bind_addr:      {}", rec.bind_addr);
                println!("  public_url:     {}", rec.public_url);
                println!("  data_dir:       {}", rec.data_dir.display());
                println!("  hindsight_bank: {}", rec.hindsight_bank);
                println!("  systemd_unit:   {}", rec.systemd_unit);
            }
        }
        ProAction::Start { customer_id } => {
            let mgr = build_manager(&args, false)?;
            let rec = mgr.start(&customer_id)?;
            if args.json {
                println!("{}", serde_json::to_string_pretty(&rec)?);
            } else {
                println!(
                    "Started {} on {} (pid={:?})",
                    rec.customer_id, rec.bind_addr, rec.pid
                );
            }
        }
        ProAction::Stop { customer_id } => {
            let mgr = build_manager(&args, false)?;
            let rec = mgr.stop(&customer_id)?;
            if args.json {
                println!("{}", serde_json::to_string_pretty(&rec)?);
            } else {
                println!("Stopped {}", rec.customer_id);
            }
        }
        ProAction::Restart { customer_id } => {
            let mgr = build_manager(&args, false)?;
            let rec = mgr.restart(&customer_id)?;
            if args.json {
                println!("{}", serde_json::to_string_pretty(&rec)?);
            } else {
                println!(
                    "Restarted {} on {} (pid={:?})",
                    rec.customer_id, rec.bind_addr, rec.pid
                );
            }
        }
        ProAction::Pause {
            customer_id,
            reason,
        } => {
            let mgr = build_manager(&args, false)?;
            let rec = mgr.pause(&customer_id, &reason)?;
            if args.json {
                println!("{}", serde_json::to_string_pretty(&rec)?);
            } else {
                println!(
                    "Paused {} (reason={}, data preserved)",
                    rec.customer_id, reason
                );
            }
        }
        ProAction::Resume { customer_id } => {
            let mgr = build_manager(&args, false)?;
            let rec = mgr.resume(&customer_id)?;
            if args.json {
                println!("{}", serde_json::to_string_pretty(&rec)?);
            } else {
                println!("Resumed {} on {}", rec.customer_id, rec.bind_addr);
            }
        }
        ProAction::Health { customer_id } => {
            let mgr = build_manager(&args, false)?;
            let h = mgr.health(&customer_id).await?;
            if args.json {
                println!("{}", serde_json::to_string_pretty(&h)?);
            } else {
                println!(
                    "{}: healthy={} status={:?} bind={} http={:?} err={:?}",
                    h.customer_id, h.healthy, h.status, h.bind_addr, h.http_status, h.error
                );
            }
        }
        ProAction::Deprovision {
            customer_id,
            retention_days,
            no_export,
        } => {
            let mgr = build_manager(&args, false)?;
            let receipt = mgr.deprovision(
                &customer_id,
                &DeprovisionPolicy {
                    export_encrypted_archive: !no_export,
                    retention_days,
                },
            )?;
            if args.json {
                // Omit raw archive key from JSON stdout by default unless explicitly needed;
                // print sha256 + path + purge schedule safely.
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "customer_id": receipt.customer_id,
                        "deprovisioned_at": receipt.deprovisioned_at,
                        "archive_path": receipt.archive_path,
                        "archive_sha256": receipt.archive_sha256,
                        "purge_after": receipt.purge_after,
                        "active_data_removed": receipt.active_data_removed,
                        "port_released": receipt.port_released,
                    }))?
                );
            } else {
                println!("Deprovisioned {}:", receipt.customer_id);
                println!("  active_data_removed: {}", receipt.active_data_removed);
                println!("  port_released:       {}", receipt.port_released);
                if let Some(p) = receipt.archive_path {
                    println!("  encrypted_archive:   {}", p.display());
                }
                if let Some(sha) = receipt.archive_sha256 {
                    println!("  archive_sha256:      {sha}");
                }
                if let Some(purge) = receipt.purge_after {
                    println!("  purge_after:         {purge}");
                }
            }
        }
        ProAction::PurgeExpired => {
            let mgr = build_manager(&args, false)?;
            let purged = mgr.purge_expired_archives(Utc::now())?;
            if args.json {
                println!("{}", serde_json::to_string_pretty(&purged)?);
            } else if purged.is_empty() {
                println!("No expired Pro archives to purge.");
            } else {
                println!("Purged expired archives: {}", purged.join(", "));
            }
        }
        ProAction::List => {
            let mgr = build_manager(&args, false)?;
            let items = mgr.list_customers()?;
            if args.json {
                println!("{}", serde_json::to_string_pretty(&items)?);
            } else if items.is_empty() {
                println!(
                    "No Pro customer gateways provisioned under {}",
                    args.root.display()
                );
            } else {
                for c in items {
                    println!(
                        "{:<24} {:<14} {:<16} {}",
                        c.customer_id,
                        format!("{:?}", c.status),
                        c.bind_addr,
                        c.public_url
                    );
                }
            }
        }
        ProAction::Billing { action } => {
            let mgr = Arc::new(build_manager(&args, true)?);
            let billing = ProBillingManager::new(&args.root, ProBillingConfig::default(), mgr);
            match action {
                ProBillingAction::Status { customer_id } => {
                    let acct = billing
                        .get_account(&customer_id)?
                        .ok_or_else(|| anyhow!("unknown Pro billing account '{customer_id}'"))?;
                    if args.json {
                        println!("{}", serde_json::to_string_pretty(&acct)?);
                    } else {
                        println!(
                            "{}: state={:?} gateway={:?} notices={}",
                            acct.customer_id,
                            acct.state,
                            acct.gateway_public_url,
                            acct.notices.len()
                        );
                    }
                }
                ProBillingAction::SimulateLifecycle {
                    customer_id,
                    display_name,
                    email,
                } => {
                    let test_secret = "whsec_local_simulation_only";
                    let now = Utc::now().timestamp();
                    let s1 = billing.start_signup(ProSignupRequest {
                        customer_id: customer_id.clone(),
                        display_name,
                        email: email.clone(),
                        test_mode: true,
                    })?;

                    let deliver = |id: &str, kind: &str, obj: serde_json::Value| -> Result<_> {
                        let raw = serde_json::to_vec(&serde_json::json!({
                            "id": id,
                            "type": kind,
                            "data": { "object": obj }
                        }))?;
                        let sig = build_stripe_signature_header(&raw, now, test_secret)?;
                        billing.handle_signed_webhook(&raw, &sig, test_secret, now)
                    };

                    let o1 = deliver(
                        &format!("evt_sim_checkout_{now}"),
                        "checkout.session.completed",
                        serde_json::json!({
                            "id": s1.checkout_session_id,
                            "customer": format!("cus_sim_{customer_id}"),
                            "subscription": format!("sub_sim_{customer_id}"),
                            "client_reference_id": customer_id,
                            "customer_email": email,
                        }),
                    )?;
                    let o2 = deliver(
                        &format!("evt_sim_fail_{now}"),
                        "invoice.payment_failed",
                        serde_json::json!({
                            "customer": format!("cus_sim_{customer_id}"),
                            "subscription": format!("sub_sim_{customer_id}"),
                        }),
                    )?;
                    let o3 = deliver(
                        &format!("evt_sim_paid_{now}"),
                        "invoice.paid",
                        serde_json::json!({
                            "customer": format!("cus_sim_{customer_id}"),
                            "subscription": format!("sub_sim_{customer_id}"),
                        }),
                    )?;
                    let o4 = deliver(
                        &format!("evt_sim_cancel_{now}"),
                        "customer.subscription.deleted",
                        serde_json::json!({
                            "id": format!("sub_sim_{customer_id}"),
                            "customer": format!("cus_sim_{customer_id}"),
                        }),
                    )?;

                    let summary = serde_json::json!({
                        "customer_id": customer_id,
                        "price_status": "NEEDS_DECISION (not set by simulation)",
                        "steps": [
                            { "step": "signup", "state": s1.state },
                            { "step": "provision", "action": o1.action_taken, "state": o1.new_state },
                            { "step": "failed_payment_pause", "action": o2.action_taken, "state": o2.new_state },
                            { "step": "payment_recovered_resume", "action": o3.action_taken, "state": o3.new_state },
                            { "step": "cancel_and_archive", "action": o4.action_taken, "state": o4.new_state },
                        ]
                    });
                    println!("{}", serde_json::to_string_pretty(&summary)?);
                }
            }
        }
    }
    Ok(())
}
