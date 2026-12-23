# Onyx-Linux Cron Migration Kit (Hermes Cron → systemd + Modesty Standing Orders)

Audited disposition of all 26 jobs in `~/.hermes/cron/jobs.json` so Hermes cron can be retired cleanly without losing monitoring or burning LLM tokens on deterministic probes.

## Disposition Table

| Hermes Job | Previous Schedule | Target | Notes |
|---|---|---|---|
| `fleet-health-alert`, `onyx-health-watch`, `pulse-telemetry` | 2–240m | `fleet-health-board.service` + `fleet-verify-watch.timer` | Keeps `:8778` heartbeat receiver always-on and checks drift with zero LLM cost |
| `contoso-inbox-watch` | Mon 08:00 | `~/contoso-ledger/out/contoso-inbox-watch.{service,timer}` | Deterministic Python script + `bean-check` gate |
| `wan-recovery-watch`, `portal-winhost-watchdog`, `PoiG AI door down alert`, `bitlocker-userb-watch` | 2–30m | Deterministic `systemd --user` timers | Keep as lightweight shell/Python probes (no LLM turn needed) |
| `night-shift`, `memory-consolidation`, `vault-harvest`, `fleet-maintenance` | 01:00–04:30 | `orders.firm.toml` + `deploy/systemd/modesty-watch.timer` | Bounded Tier 0/1 Modesty Standing Orders |
| `vault-weekly-sweep`, `salvage-scout`, `switchyard-cloud-refresh`, `apple-dev-approval-watch`, `cve-98432-kernel-watch` | daily/weekly | Optional Standing Orders or retire once one-off watch completes | Review before enabling |
| `qwen4-weights-watch`, `oa-fleet-status` (empty prompt), `oa-worker-watchdog`, `daily-theme`, `oa-review-autopilot`, `oa-fix-autopilot`, `oa-night-mode-on/off`, `MOD-283` | disabled/stale | **Retire** | Already disabled or superseded by `glimmer-1.5-abliterated` |

## Enable on Onyx-Linux

```bash
# 1. Always-on Fleet Health board (restores Windows Modesty desk heartbeats on :8778)
cp deploy/linux/firm-timers/fleet-health-board.service ~/.config/systemd/user/
cp deploy/linux/firm-timers/fleet-verify-watch.service ~/.config/systemd/user/
cp deploy/linux/firm-timers/fleet-verify-watch.timer ~/.config/systemd/user/

# 2. Modesty Standing Orders & watchstander timer
cp deploy/linux/firm-timers/orders.firm.toml ~/.modesty/orders.firm.toml
cp deploy/systemd/modesty-watch.service ~/.config/systemd/user/
cp deploy/systemd/modesty-watch.timer ~/.config/systemd/user/

# 3. Reload & start
systemctl --user daemon-reload
systemctl --user enable --now fleet-health-board.service fleet-verify-watch.timer modesty-watch.timer
```
