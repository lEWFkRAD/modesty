//! MOD-871: `modesty setup` interactive and scriptable first-run CLI flow.

use std::io::{self, BufRead, IsTerminal, Write};

use anyhow::{bail, Context, Result};
use chrono::Utc;
use clap::Args;
use modesty_core::{
    collect_hardware_profile, default_barbatos_config_dir, evaluate_hardware_recommendations,
    install_pack_and_engine, launch_spec_for_pack, maybe_refresh_recommendations,
    save_first_run_state, update_config_toml_for_pack, write_active_barbatos_profile, BasaltClient,
    ChatMessage, EngineKind, EngineSupervisor, FirstRunState, InstallStage, LlmClientConfig,
    ModestyConfig, PackRecommendation, RecommendationReport, ThinkingLevel,
};
use modesty_core::{resolve_secret_handle, LOCAL_MODEL_KEY_HANDLE};
use modesty_secrets::SecretVault;
use serde_json::json;
use tokio::sync::RwLock;

#[derive(Clone, Debug, Args)]
pub struct SetupArgs {
    /// Model pack ID to install (e.g. qwen3.8-27b-q4-k-m or gemma-4-12b-qat-q4)
    #[arg(long)]
    pub pack: Option<String>,
    /// Run without interactive prompts (uses --pack or top recommended compatible pack)
    #[arg(long)]
    pub non_interactive: bool,
    /// Force a check for updated model recommendations before displaying options
    #[arg(long)]
    pub refresh: bool,
    /// Download, verify, and configure the pack without starting it
    #[arg(long)]
    pub no_launch: bool,
    /// Port for the local model server (default: 8717, or a free one if that is taken)
    #[arg(long)]
    pub port: Option<u16>,
    /// Send a verification greeting turn after the model starts
    #[arg(long)]
    pub verify_chat: bool,
    /// Only inspect hardware and display compatible model packs without downloading
    #[arg(long)]
    pub list_only: bool,
    /// Emit machine-readable JSON output
    #[arg(long)]
    pub json: bool,
}

const NO_COMPATIBLE_PACK: &str = "no compatible model packs found for the detected hardware";

fn select_pack_non_interactive<'a>(
    report: &'a RecommendationReport,
    requested: Option<&str>,
) -> Result<&'a PackRecommendation> {
    let packs = &report.packs;
    if let Some(pack_id) = requested.map(str::trim).filter(|s| !s.is_empty()) {
        let Some(rec) = packs
            .iter()
            .find(|r| r.pack.pack_id.eq_ignore_ascii_case(pack_id))
        else {
            let valid: Vec<&str> = packs.iter().map(|r| r.pack.pack_id.as_str()).collect();
            bail!("unknown pack '{pack_id}' (available: {})", valid.join(", "));
        };
        if !rec.compatible {
            bail!(
                "pack '{}' is not compatible with this hardware: {}",
                rec.pack.pack_id,
                rec.fit_reason
            );
        }
        return Ok(rec);
    }

    packs
        .iter()
        .find(|r| r.compatible && r.recommended)
        .or_else(|| packs.iter().find(|r| r.compatible))
        .ok_or_else(|| no_compatible_pack_error(report))
}

fn no_compatible_pack_error(report: &RecommendationReport) -> anyhow::Error {
    let reason = report.no_fit_message.as_deref();
    anyhow::anyhow!("{}", reason.unwrap_or(NO_COMPATIBLE_PACK))
}

fn select_pack_interactive(report: &RecommendationReport) -> Result<&PackRecommendation> {
    let compatible: Vec<&PackRecommendation> =
        report.packs.iter().filter(|r| r.compatible).collect();
    if compatible.is_empty() {
        return Err(no_compatible_pack_error(report));
    }
    eprintln!();
    eprint!(
        "Select a compatible pack [1-{}] (default 1): ",
        compatible.len()
    );
    io::stderr().flush()?;
    let mut line = String::new();
    io::stdin().lock().read_line(&mut line)?;
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Ok(compatible[0]);
    }
    if let Ok(idx) = trimmed.parse::<usize>() {
        if idx >= 1 && idx <= compatible.len() {
            return Ok(compatible[idx - 1]);
        }
        bail!("selection {idx} is out of range (1-{})", compatible.len());
    }
    select_pack_non_interactive(report, Some(trimmed))
}

fn print_human_summary(
    probe: &modesty_core::HardwareProfileProbe,
    outcome: &modesty_core::LoadOutcome,
    report: &RecommendationReport,
) {
    println!("Modesty First-Run Setup");
    println!(
        "  System:   {} ({}), CPU: {} ({} cores)",
        probe.os, probe.arch, probe.cpu.model, probe.cpu.logical_cores
    );
    println!(
        "  RAM/Disk: {:.1} GiB RAM ({:.1} GiB free), {:.1} GiB free disk at {}",
        probe.total_ram_gib(),
        probe.available_ram_gib(),
        probe.free_disk_gib(),
        probe.disk.target_path.display()
    );
    if probe.gpus.is_empty() {
        println!("  GPU:      No supported GPU detected");
    } else {
        for gpu in &probe.gpus {
            println!(
                "  GPU:      {} [{} / {}] {:.1} GiB VRAM",
                gpu.name,
                gpu.backend,
                gpu.arch_tag.as_deref().unwrap_or("generic"),
                gpu.vram_total_mib as f64 / 1024.0
            );
        }
    }
    if let Some(ref tier) = report.matched_tier {
        println!("  Tier:     {} - {}", tier.tier_id, tier.tier_note);
    }
    println!(
        "  Dataset:  v{} (source: {:?}{})",
        outcome.dataset.dataset_version,
        outcome.source,
        if outcome.offline_fallback {
            ", offline fallback"
        } else {
            ""
        }
    );

    println!("\nCompatible Model Packs:");
    if !report.packs.iter().any(|r| r.compatible) {
        println!("  None");
    }
    let mut compat_idx = 0usize;
    for rec in &report.packs {
        if rec.compatible {
            compat_idx += 1;
            let tag = if rec.recommended {
                " [recommended]"
            } else {
                ""
            };
            println!(
                "  {}. {} ({}){tag}",
                compat_idx, rec.pack.display_name, rec.pack.pack_id
            );
            println!(
                "     Speed: {} | Quality: {} | Size: {:.1} GiB",
                rec.tradeoffs.speed, rec.tradeoffs.quality, rec.tradeoffs.size_gib
            );
            println!("     Fit:   {}", rec.fit_reason);
            println!("     Note:  {}", rec.tradeoffs.note);
        }
    }

    let incompatible: Vec<&PackRecommendation> =
        report.packs.iter().filter(|r| !r.compatible).collect();
    if !incompatible.is_empty() {
        println!("\nIncompatible on this hardware:");
        for rec in incompatible {
            println!(
                "  - {} ({}): {}",
                rec.pack.display_name, rec.pack.pack_id, rec.fit_reason
            );
        }
    }
}

pub async fn run_setup_cmd(
    cfg: &ModestyConfig,
    args: SetupArgs,
    passphrase: Option<String>,
) -> Result<()> {
    let data_dir = ModestyConfig::expand_path(&cfg.data_dir);
    std::fs::create_dir_all(&data_dir)?;
    let packs_dir = cfg.resolved_packs_dir();
    let recs_url = cfg.resolved_recommendations_url();

    let probe = collect_hardware_profile(&packs_dir).await?;
    let outcome = maybe_refresh_recommendations(&data_dir, Some(&recs_url), args.refresh).await?;
    let report = evaluate_hardware_recommendations(&probe, &outcome.dataset);

    if !args.json {
        print_human_summary(&probe, &outcome, &report);
    }

    if args.list_only {
        if args.json {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "ok": true,
                    "hardware": probe,
                    "dataset_version": outcome.dataset.dataset_version,
                    "source": outcome.source,
                    "offline_fallback": outcome.offline_fallback,
                    "matched_tier": report.matched_tier,
                    "packs": report.packs,
                    "no_fit_message": report.no_fit_message,
                }))?
            );
        } else if let Some(ref message) = report.no_fit_message {
            println!("\n{message}");
        }
        return Ok(());
    }

    let interactive = !args.non_interactive && args.pack.is_none() && io::stdin().is_terminal();
    let selected = if interactive {
        select_pack_interactive(&report)?
    } else {
        select_pack_non_interactive(&report, args.pack.as_deref())?
    };

    if !args.json {
        println!(
            "\nInstalling {} ({}) -> {}",
            selected.pack.display_name,
            selected.pack.pack_id,
            packs_dir.display()
        );
    }

    let mut last_pct: i32 = -1;
    let installed = install_pack_and_engine(
        &outcome.dataset.hf_repo,
        &selected.pack,
        &probe,
        &data_dir,
        &packs_dir,
        |prog| {
            if args.json {
                return;
            }
            match prog.stage {
                InstallStage::Downloading => {
                    let pct = prog
                        .received_bytes
                        .saturating_mul(100)
                        .checked_div(prog.total_bytes)
                        .unwrap_or(0) as i32;
                    if pct != last_pct && (pct % 10 == 0 || pct == 100) {
                        last_pct = pct;
                        eprintln!(
                            "  downloading: {}% ({} / {} bytes)",
                            pct, prog.received_bytes, prog.total_bytes
                        );
                    }
                }
                InstallStage::Verifying | InstallStage::Installing => {
                    eprintln!("  {}", prog.message);
                }
                _ => {}
            }
        },
    )
    .await?;

    let active_profile_path = match selected.pack.engine {
        EngineKind::Barbatos => Some(write_active_barbatos_profile(
            &default_barbatos_config_dir(),
            &probe,
            report.matched_tier.as_ref(),
            &selected.pack,
            &installed.sha256,
        )?),
        EngineKind::LlamaCpp => None,
    };

    let mut launch_result = None;
    let mut verification_reply: Option<String> = None;
    let supervisor = EngineSupervisor::new();

    if !args.no_launch {
        if !args.json {
            eprintln!("  starting the model, which can take a few minutes...");
        }
        let spec = launch_spec_for_pack(
            &selected.pack,
            &installed,
            active_profile_path.clone(),
            args.port,
        );
        let vault = RwLock::new(
            SecretVault::open_or_create_auto(&data_dir, passphrase.as_deref())
                .context("failed to open secrets vault")?,
        );
        let launched = supervisor
            .launch_and_activate(spec, &data_dir, &vault, None)
            .await?;

        if args.verify_chat {
            let key_vault = vault.read().await;
            let client = BasaltClient::new(LlmClientConfig {
                base_url: launched.base_url.clone(),
                model: launched.served_model_id.clone(),
                tir_mode: "off".to_string(),
                api_key: launched
                    .managed
                    .as_ref()
                    .and_then(|_| resolve_secret_handle(&key_vault, LOCAL_MODEL_KEY_HANDLE)),
                ..LlmClientConfig::default()
            });
            let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
            let msgs = vec![ChatMessage {
                role: "user".to_string(),
                content: "Reply with a short confirmation that you are ready.".to_string(),
                reasoning_content: None,
                tool_call_id: None,
                name: None,
                tool_calls: None,
                images: None,
                tir_hops: None,
            }];
            let comp = client
                .stream_chat_with(
                    &launched.served_model_id,
                    ThinkingLevel::Off,
                    &msgs,
                    &[],
                    tx,
                )
                .await?;
            verification_reply = Some(comp.content);
        }

        launch_result = Some(launched);
        supervisor.stop().await;
    } else {
        let base_url = cfg.base_url.clone();
        update_config_toml_for_pack(&data_dir, &base_url, &selected.pack.served_model_id)?;
    }

    let state = FirstRunState {
        completed: true,
        installed_pack_id: Some(selected.pack.pack_id.clone()),
        installed_pack_path: Some(installed.path.to_string_lossy().into_owned()),
        active_model: Some(selected.pack.served_model_id.clone()),
        updated_at: Utc::now().to_rfc3339(),
        managed_engine: launch_result.as_ref().and_then(|l| l.managed.clone()),
    };
    let state_path = save_first_run_state(&data_dir, &state)?;

    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "ok": true,
                "hardware": probe,
                "dataset_version": outcome.dataset.dataset_version,
                "pack": selected.pack,
                "installed": installed,
                "active_profile_path": active_profile_path,
                "first_run_state_path": state_path,
                "launch": launch_result,
                "verification_reply": verification_reply,
            }))?
        );
    } else {
        println!("\nSetup complete:");
        println!("  Pack:    {}", installed.path.display());
        println!("  SHA-256: {}", installed.sha256);
        if let Some(ref path) = active_profile_path {
            println!("  Profile: {}", path.display());
        }
        if let Some(ref lr) = launch_result {
            println!("  Engine:  verified at {}", lr.base_url);
        }
        if let Some(ref reply) = verification_reply {
            println!("  Reply:   {}", reply.trim());
        }
        println!("Run `modesty` (TUI) or `modesty ui` (Desktop) to start chatting.");
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use modesty_core::{
        evaluate_hardware_recommendations, load_bundled_dataset, CpuProbe, DiskProbe, GpuProbe,
        HardwareProfileProbe, RamProbe,
    };
    use std::path::PathBuf;

    #[test]
    fn non_interactive_pack_selection_respects_compatibility_and_explicit_pack() {
        let ds = load_bundled_dataset().unwrap();
        let rtx_3060 = HardwareProfileProbe {
            os: "linux".to_string(),
            arch: "x86_64".to_string(),
            cpu: CpuProbe {
                model: "Core i5".to_string(),
                physical_cores: 6,
                logical_cores: 12,
            },
            ram: RamProbe {
                total_mib: 32768,
                available_mib: 24000,
            },
            gpus: vec![GpuProbe {
                name: "NVIDIA GeForce RTX 3060".to_string(),
                vendor: "nvidia".to_string(),
                backend: "cuda".to_string(),
                arch_tag: Some("sm_86".to_string()),
                mac_silicon_tier: None,
                vram_total_mib: 12288,
                vram_free_mib: 11800,
                compute_cap: Some("8.6".to_string()),
                driver_version: Some("560.35.03".to_string()),
            }],
            disk: DiskProbe {
                target_path: PathBuf::from("/tmp"),
                total_bytes: 500_000_000_000,
                free_bytes: 120_000_000_000,
            },
        };
        let report = evaluate_hardware_recommendations(&rtx_3060, &ds);
        let auto_pick = select_pack_non_interactive(&report, None).unwrap();
        assert!(auto_pick.compatible);

        let err = select_pack_non_interactive(&report, Some("qwen3.8-27b-q4-k-m")).unwrap_err();
        assert!(err.to_string().contains("not compatible"));

        let explicit = select_pack_non_interactive(&report, Some("gemma-4-12b-qat-q4")).unwrap();
        assert_eq!(explicit.pack.pack_id, "gemma-4-12b-qat-q4");

        let retired = select_pack_non_interactive(&report, Some("bonsai-27b-q1_0")).unwrap_err();
        assert!(retired.to_string().contains("unknown pack"));

        // With no compatible pack, setup stops with the message instead of picking one.
        let mut no_gpu = rtx_3060;
        no_gpu.gpus.clear();
        let report = evaluate_hardware_recommendations(&no_gpu, &ds);
        let err = select_pack_non_interactive(&report, None).unwrap_err();
        assert_eq!(Some(err.to_string()), report.no_fit_message);
        assert!(err.to_string().contains("OpenAI-compatible server"));
        assert!(err.to_string().contains("Modesty Pro"));
    }
}
