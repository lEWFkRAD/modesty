# Modesty Windows Enterprise Fleet Deployment

This folder contains the repeatable enterprise deployment, update, memory-isolation, and compliance telemetry kit for Contoso firm Windows workstations.

## Architecture

1. **Canonical Windows data directory (`%LOCALAPPDATA%\Modesty`):**
   - Matches `modesty-core` (`default_modesty_data_dir()`) and `modesty-desktop` (`modesty_dir()`) across both MSIX and direct staff installs (overrideable via `MODESTY_DATA_DIR`).
   - `install-staff.ps1` and `update-modesty.ps1` automatically and non-destructively migrate user state (`config.toml`, `vault.enc`, `master.key`, SQLite DBs, tokens, opt-in plugins, skills) from legacy `%USERPROFILE%\.modesty` into `%LOCALAPPDATA%\Modesty`, and repair stale `data_dir = "~/.modesty"` / `model = "qwen4-35b-a3b"` entries in `config.toml` (with a timestamped `.bak` copy).
2. **Layered firm config (`config.firm.toml` + `config.toml`):**
   - `config.firm.toml` is fleet-managed and overwritten on updates (`glimmer-1.5-abliterated` at `https://api.onyxisystems.com/v1`). The key is not in the file: it is read from `secret://model/api_key` in the desk's vault.
   - `config.toml` holds per-desk preferences (`cwd`, `thinking_level`, private `hindsight_bank = "staff-<desk>"`).
   - Hard security locks are enforced in `modesty-core`: user edits in `config.toml` can never remove firm `deny_command_patterns`, weaken `Confirm`/`Deny` policy decisions, enable `auto_approve`, unhide restricted models, or redirect private memory writes onto `hindsight_shared_bank`.
3. **Split Hindsight memory + zero-SSH HTTP team wiki:**
   - Each workstation has a private bank (`staff-<computername>`) and an optional read-only shared firm bank (`firm-shared`). Recall merges both with explicit bank labels; retain defaults to the private desk bank.
   - `scripts/team_wiki_http_mcp.py` runs on WINHOST (`:8095/mcp`) with SHA-256 hashed per-user bearer tokens and strict per-user write confinement (`team-wiki/<user>/*.md`), eliminating Administrator SSH keys on staff PCs.
4. **SHA-256 release channels (`canary` -> `stable`):**
   - `publish-release.ps1` stages `modesty.exe`, `modesty-desktop.exe`, `config.firm.toml`, `scopes.staff.toml`, fleet MCP manifests, `desktop/` renderer assets, updater/heartbeat scripts, and skills under `\\WINHOST\M\modesty-deploy\releases\<version>\` and updates `channels\canary.json` or `channels\stable.json`.
   - `update-modesty.ps1` runs on staff PCs (logon + daily scheduled task) with zero Rust toolchain required. It verifies the SHA-256 hash of `modesty.exe` before touching the running binary and automatically rolls back if `/api/health` fails.
5. **Native Rust desktop app for staff (`ModestyDesktop.psm1`):**
   - Ships the native `tao`/`wry` (WebView2) binary `modesty-desktop.exe` plus `desktop/` frontend assets (`renderer/`, `widget/`, icons) — no Electron or Node.js runtime needed.
   - `publish-release.ps1` records `desktop.binary_sha256` and `desktop.assets_tree_sha256` in `manifest.json`. Build both binaries on Windows with `cargo build --release -p modesty-cli -p modesty-desktop` (or pull them from a tagged GitHub draft release).
   - `install-staff.ps1` and `update-modesty.ps1` install `modesty-desktop.exe` into hash-versioned `%LOCALAPPDATA%\Modesty\desktop-bin\<sha12>\` (so an open Modesty window never blocks an unattended update), mirror frontend assets into `%LOCALAPPDATA%\Modesty\desktop\`, prune legacy Electron directories, and write Start-menu and Desktop `Modesty.lnk` shortcuts. `-NoDesktopShortcut` skips the desktop icon; `-SkipDesktop` skips the desktop app. A desktop failure never fails or rolls back the server.
6. **Central Fleet Health & audit-chain heartbeat:**
   - `send-heartbeat.ps1` posts strictly non-PII workstation telemetry (`version`, `channel`, `firm_config_active`, `auto_approve`, `mcp_tool_count`, `audit_ok`, `audit_verified`, `audit_head_hash`) every 15 minutes to Onyx's Fleet Health board (`:8778/api/modesty/heartbeat`).

## Quick start

### 0. Build both Windows release binaries (on User-B or CI)
```powershell
cargo build --release -p modesty-cli -p modesty-desktop
```

### 1. Publish a canary release (from User-B or CI)
```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File deploy\windows\publish-release.ps1 -Channel canary
```

### 2. Install or onboard a staff workstation (e.g. Reception)
```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File deploy\windows\install-staff.ps1 `
    -Channel stable `
    -InstallUpdaterTask `
    -HeartbeatUrl "http://onyx-linux.tail0a1b2c.ts.net:8778/api/modesty/heartbeat" `
    -HeartbeatToken "<token-from-onyx>"
```
Add `-EnableSage50` only on authorized accounting machines.

Then store the model key on that desk (it asks for the key and does not show it in the shell history). Until then Modesty runs but cannot answer:
```powershell
& "$env:USERPROFILE\.local\bin\modesty.exe" secret set model api_key --data-dir "$env:LOCALAPPDATA\Modesty"
```
On a desk that already has Modesty, `install-staff.ps1` and `update-modesty.ps1` change nothing while the key is missing; the updater writes `SKIPPED` to `updater.log`. An updater from before 2026-12-30 does not check this, so store the key on such a desk before you publish to its channel.

> **One-time migration note for pre-Dec-2026 desks:** Desks whose existing `"Modesty Updater"` scheduled task still points at `%USERPROFILE%\.modesty\update-modesty.ps1` must be upgraded once via `fleet-push-modesty.ps1 -Stage push` or by running the new `install-staff.ps1` / `releases\<ver>\update-modesty.ps1`. That migrates state into `%LOCALAPPDATA%\Modesty` and repoints the scheduled tasks; all future updates then pull automatically.

Keep `gateway_auth` at `warn` on staff PCs until the gateway's log shows no more callers without a token.
`fleet-push-modesty.ps1 -Stage check` is one of them: it asks `/api/plugins` without it.

### 3. Promote canary to stable after testing
```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File deploy\windows\publish-release.ps1 -PromoteCanaryToStable
```

### 4. Deploy zero-SSH HTTP team-wiki on WINHOST
```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File deploy\windows\install-team-wiki-server.ps1 -IssueFor @("userb","robin","cameron","casey","reception")
```

### 5. Connect a desk to the person's own mail
Run as the desk's user while that person is signed in, then restart Modesty Server:
```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File deploy\windows\mail\install-mail-bridge.ps1 -Client Outlook      # or Thunderbird
```
The installer adds a small helper that runs in the person's Windows session (task
`Modesty Outlook Bridge` or `Modesty Thunderbird Bridge`) and listens on `127.0.0.1:18796` only,
with a token sealed in the desk's vault. `-Remove` takes it away again.

- Tools, with the prefix `outlook_` or `thunderbird_`: `status`, `folders`, `search`, `read`, `save_attachment`, `draft`. The last two always ask first. Nothing sends, deletes or moves mail.
- **Outlook** needs the classic program with a mail profile; the new Outlook app has no such interface. Modesty Server runs in session 0 and cannot reach it, hence the helper. If Outlook is closed, the helper starts it in the background and lets go after 10 idle minutes. A draft is saved in the Drafts folder.
- **Thunderbird** mail is read straight from its files, for reading only, whether Thunderbird is open or not. A draft opens as a message window on the person's screen.
- New mail may not arrive until the person opens the mail program; the tools warn when the newest mail is more than 3 days old.
- Attachments go to `attachments` in the helper's folder under `%LOCALAPPDATA%\Modesty` and are removed after 14 days. `bridge.log` holds tool names and counts, never mail text.
- `test-thunderbird-bridge.ps1` checks the Thunderbird helper against a made-up mailbox.
- Do not call `POST /api/connectors/reload-all` on a desk with plugins outside `allowed_plugins`: a reload enforces the list, startup does not, so those plugins drop until the next restart. `POST /api/connectors/<name>/reload` is safe.
