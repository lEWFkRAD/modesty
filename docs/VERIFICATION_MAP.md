# Verification Map

Cold-start verification for the Modesty Desktop GUI, the embedded gateway SSE lifecycle, and the native WebKit shell. Every command runs offline against a temporary data directory and loopback ephemeral ports. Nothing touches live `:8790`, the live `~/.modesty` directory, or the GPU Barbatos service.

## Commands

```bash
# Rust formatting gate
cargo fmt --all -- --check

# Desktop shell clippy gate (zero warnings)
CARGO_TARGET_DIR=/home/modesty-owner/.hermes/cache/scratch/sdlc-targets/w4 \
  cargo clippy --offline -p modesty-desktop --all-targets -- -D warnings

# Desktop shell unit tests (9 tests: response helper, protocol assets,
# traversal, symlinks, sensitive home paths, bind addr, loopback, UI scale, MIME)
CARGO_TARGET_DIR=/home/modesty-owner/.hermes/cache/scratch/sdlc-targets/w4 \
  cargo test --offline -p modesty-desktop

# Harness syntax check (Python 3 stdlib only, no pip or npm packages)
python3 -m py_compile scripts/verify_desktop.py

# Headless Chrome CDP run (required proof scenario set)
python3 scripts/verify_desktop.py --mode headless \
  --scenarios boot,themes,m01-decks,chat-stream,session-switch \
  --out-dir /home/modesty-owner/.hermes/cache/scratch/verify-desktop-proof \
  --modesty-bin /home/modesty-owner/modesty/target/release/modesty

# Optional extended run including EOF reconciliation
python3 scripts/verify_desktop.py --mode headless --scenarios all \
  --out-dir /home/modesty-owner/.hermes/cache/scratch/verify-desktop-all \
  --modesty-bin /home/modesty-owner/modesty/target/release/modesty

# Native WebKit shell probe (needs DISPLAY or WAYLAND_DISPLAY; exits 0 with
# skipped metrics on a headless host)
python3 scripts/verify_desktop.py --mode webkit \
  --out-dir /home/modesty-owner/.hermes/cache/scratch/verify-desktop-proof \
  --modesty-bin /home/modesty-owner/modesty/target/release/modesty \
  [--desktop-bin /path/to/modesty-desktop] [--idle-cpu-max 5.0] [--settle-timeout 20]
```

How the headless harness works: it starts a canned OpenAI/Barbatos SSE mock on `127.0.0.1:0`, starts `modesty serve --bind 127.0.0.1:<ephemeral>` with a temp `MODESTY_DATA_DIR` and temp `config.toml`, serves `desktop/renderer/` through a same-origin static proxy that injects a small `window.modestyDesktop` shim (mirroring `crates/modesty-desktop/src/bridge.js`), drives real headless Chrome over CDP, and writes `report.json` plus PNG screenshots. Mock scenarios are selected by prompt keyword: default `stream-normal`, `SLOW_STREAM` (spaced chunks for mid-stream switching), and `EOF_NO_DONE` (partial content then connection close with no terminal `DONE`). Cleanup kills Chrome, `modesty serve`, the mock, the static proxy, and the temp directory in a `finally` block.

## UI surface map

| Surface | Entry point / JS module | DOM hooks | Verification scenario |
| --- | --- | --- | --- |
| Boot shell and bridge | `desktop/renderer/index.html`, `app.js` `init()`, injected shim mirroring `crates/modesty-desktop/src/bridge.js` | `window.__modestyReady`, `window.StudioHost`, `#sessions`, `#msg`, `#send` | `boot` |
| Chat composer and SSE stream | `app.js` `send()`, `consumeSseStream()`, `apiStreamFetch()`, `readSseEvents()` | `#msg`, `#send`, `#chat .msg-row.user .bubble`, `#chat .msg-row.assistant .bubble`, `#send.streaming` | `chat-stream`, `session-switch`, `eof-reconcile` |
| Sessions list and switching | `app.js` `refreshSessions()`, `selectSession()`, `createNewChat()`, `session_messages_via_api` | `#sessions`, `.session-item[data-session-id]`, `.session-title`, `#new-session`, `#session-search` | `chat-stream`, `session-switch` |
| Six curated themes | `app.js` `applyTheme()`; `index.html` theme dots and settings cards; `modules/m01-pill-theme.js` theme strip | `body[data-theme]`, `[data-pick-theme="rack\|nocturne\|nocturne-paper\|instrument\|daylight\|oled"]`, `[data-m01-theme]` | `themes` (screenshot per theme), `m01-decks` |
| M-01 pill decks | `desktop/renderer/modules/m01-pill-theme.js` `mountPills()`, `togglePill()` | `.m01-exp-pill`, `.m01-exp-trigger`, `.m01-exp-deck`, `#m01-desk-mode-pill`, `#m01-desk-panels-pill`, `#m01-desk-sessions-pill`, `#m01-desk-sidecar-pill`, `#m01-desk-hw-pill`, `[data-m01-mode]`, `[data-m01-panel]`, `[data-m01-new-chat]` | `m01-decks` (menu, panels, sessions decks), `boot` (pill count) |
| Split Chat and Inspector | `desktop/renderer/modules/split-chat.js` `init()` / `open()`; `app.js` `renderSplitCanvas()`, `toggleSplitCanvas()` | `#split-toggle-btn`, `#split-inspector`, `#split-tabs .split-tab[data-split-tab]`, `#split-inspector-body`, `.session-item .sess-act-btn`, `.split-chat-pane`, `.split-msg-input` | boot checks Inspector hooks present; interactive open and split panes are manual |
| Settings hub | `app.js` `switchView()`, `loadSettings()`, `loadMemory()`, `loadGateways()`, `loadAudit()` | `.nav-item[data-view="settings"]`, `#settings-subnav .subnav-tab[data-subview]`, `#view-settings`, `#set-base-url`, `#set-ui-scale`, `#set-save-policy`, `#refresh-settings` | `boot` API sanity only; no dedicated settings scenario |
| Approvals | `app.js` `loadApprovals()`, `buildApprovalCardDom()`, `decideApprovalStream()` | `.nav-item[data-view="approvals"]`, `#view-approvals`, `#approvals-list`, `#refresh-approvals`, `#sidebar-approvals-alert`, `.approval-card`, `[data-ap="approve"]`, `[data-ap="deny"]` | `boot` status poll only; no dedicated approvals scenario |
| Desktop asset serving and IPC | `crates/modesty-desktop/src/main.rs` `serve_protocol_asset()`, `build_response()`, `handle_ipc()`, `bridge.js` | `modesty://localhost/renderer/index.html`, `window.modestyDesktop`, `window.modestyWidget` | `cargo test -p modesty-desktop`; `--mode webkit` launches the real shell |

## Evidence artifacts by subsystem

| Subsystem | Produced by | Required evidence |
| --- | --- | --- |
| Rust desktop shell | `cargo fmt`, `cargo clippy`, `cargo test` | fmt exit 0; clippy exit 0 with no warnings; 9 unit tests passed, 0 failed |
| Headless GUI and SSE | `scripts/verify_desktop.py --mode headless` | `report.json` has `overall: PASS`, every requested scenario `status: PASS`, zero `console_errors`, zero `page_errors`, zero `api_failures`; exit code 0 |
| Screenshots | same headless run | Non-empty PNGs in `--out-dir`: `boot.png`, six `theme-*.png` files, `m01-menu.png`, `m01-panels.png`, `m01-sessions.png`, `chat-stream.png`, `session-switch.png` (plus `eof-reconcile.png` for `all`) |
| SSE lifecycle and reconciliation | mock Barbatos + `chat-stream`, `session-switch`, `eof-reconcile` | `report.json` records mock round trip, slow request mode, session transcript intact and server persisted, EOF partial reply reconciled without connection error |
| WebKit GPU and idle CPU | `scripts/verify_desktop.py --mode webkit` | `webkit-metrics.json` has `status: pass`, `has_egl_or_gpu_libs: true`, EGL or GPU driver paths in `maps.gpu_hits`, `software_rasterizer_loaded: false` preferred, `idle_cpu_pct <= idle_cpu_max` over the 3 second sample, which starts once startup work has stopped (`settled: true`, `settle_ms`) or after `--settle-timeout` seconds; on a headless host `status: skipped` with exit 0 and a clear reason |
| Harness compliance | `python3 -m py_compile scripts/verify_desktop.py` | clean exit 0; stdlib imports only; loopback ephemeral ports; `finally` cleanup verified by no leftover Chrome, `modesty serve`, or `modesty-desktop` processes |
