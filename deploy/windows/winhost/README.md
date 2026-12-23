# WINHOST Modesty Hub Cutover Runbook

Replaces WINHOST's multi-profile Hermes gateway (`:8642/:8643/:8645`) and Honcho (`:8010`) with a single Modesty hub daemon while leaving all standalone HTTP MCP services untouched.

## Services that STAY running on WINHOST (transport-agnostic)
- `anydoc-mcp` (`:8091/mcp`)
- `openaccountants` (`:8092/mcp`)
- `zvec-grep` (`:8093/zvec`)
- `contoso_clients` (`:8094/mcp`, token-gated)
- `team-wiki` (`:8095/mcp`, installed via `..\install-team-wiki-server.ps1`)
- `oa-cite` (`:8096/mcp`, installed via `..\install-oa-cite-server.ps1`)

## Cutover Sequence

1. **Install Modesty Hub alongside Hermes** (non-disruptive — binds loopback `:8790`):
   ```powershell
   powershell -NoProfile -ExecutionPolicy Bypass -File deploy\windows\winhost\install-winhost-hub.ps1
   ```
2. **Pair `modesty-peer` E2EE messaging** between WINHOST, Onyx-Linux, User-B, and Mac mini-1 (replacing `~/.hermes/scripts/message_agent.py` and `scripts/fleet_mcp.py`).
3. **Cut over Telegram bot** (stop Hermes Telegram poller FIRST so two pollers never fight over `getUpdates`):
   - Store the Telegram bot token in Modesty's vault (`modesty secret set telegram bot_token`).
   - Add Jeff's chat ID to `telegram_allowed_chat_ids` in `%LOCALAPPDATA%\Modesty\config.toml` and restart `Modesty Hub`.
4. **Migrate Honcho → Hindsight:**
   - Export any durable firm memories from WINHOST's Honcho (`:8010`) into Hindsight (`firm-shared` / `winhost-hub` banks on `onyx-linux.tail0a1b2c.ts.net:9177`).
   - Verify recall via `hindsight_recall` in Modesty.
5. **Burn-in (1–2 weeks), then decommission Hermes on WINHOST:**
   - Stop/disable WINHOST's Hermes gateway service (`:8642/:8643/:8645`), Honcho (`:8010`), and `D:\hermes-deploy\fleet-push.ps1` scheduled tasks.
   - Archive `%LOCALAPPDATA%\hermes` for 30 days before pruning.
