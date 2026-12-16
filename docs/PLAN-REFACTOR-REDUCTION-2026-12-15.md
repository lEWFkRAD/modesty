# Modesty Harness & GUI Refactor and Code Reduction Plan (2026-12-15)

## Goal
Cut the Modesty codebase from 173,054 LOC to ~90,000-105,000 LOC (a 40-48% reduction) while decomposing the biggest monoliths (`run_rounds`, `try_execute_memory_tool`, `styles.css`, `app.js`), preserving all live M-01 GUI polish, and keeping zero regressions across CI gates and live inference.

## Current Baseline (Verified 2026-12-15 on `fleet/live`)

Total tracked source across `crates/` and `desktop/`: **173,054 LOC** (up from ~128K Rust LOC on 2026-12-12, even after Electron `node_modules/`, `morning-desk.js`, and `sessions-watch.js` were deleted).

| Area | Current LOC | Biggest Concentration Points |
|---|---:|---|
| `crates/modesty-core` | 48,044 | `turn_loop.rs` (4,357; `run_rounds` alone is 2,349), `sites.rs` (2,934), `runtime/mod.rs` (2,734), `watchstander.rs` (2,553), `tool_dispatch.rs` (2,533; `try_execute_memory_tool` is 899), `github_update.rs` (1,658), `senses/` (2,273), `decision.rs` (1,013), `orders.rs` (968), `desk.rs` (634) |
| `crates/modesty-gateways` | 27,538 | `assets/web_ui.html` (3,618), `telegram.rs` (2,088), `connectors.rs` (1,573), `routes/sdoc.rs` (1,568), `routes/preview.rs` (1,421), `web.rs` (1,302), `peers_worker.rs` (1,271), `peers.rs` (1,255), `routes/artifacts.rs` (1,236), `routes/burrow.rs` (991), `routes/studio.rs` (709), `excel.rs` (570), `doc_reader.rs` (536) |
| `crates/modesty-hologram` | 14,312 | Standalone OpenGL 3D mascot inside the main workspace |
| `crates/modesty-tui` | 12,310 | `render.rs` (3,993), `input.rs` (2,392), `state.rs` (1,944) |
| `crates/modesty-llm` + `effects` + `jobs` + `cli` + `plugins` + `rsi` + `secrets` + `desktop` | 31,183 | `modesty-jobs` (6,331), `modesty-effects` (6,466; 3,397 tests), `modesty-llm` (7,500), `modesty-cli` (4,757) |
| `crates/modesty-peer` + `relay` + `agy-mcp` | 7,238 | Companion P2P crates and standalone MCP binary |
| `desktop/` | 32,525 | `styles.css` (8,989; 191 `instrument`, 115 `rack`, 115 `nocturne` overrides), `app.js` (5,252; 112 top-level functions), 18 `modules/*.js` (~13,229), `widget/` (2,306), `index.html` (1,013) |

### Key Assumptions & Guardrails
- **Thin outer membrane stays intact:** `modesty-secrets`, `modesty-effects` (policy + SSRF + audit chain), `modesty-llm` (SSE/TIR), `modesty-plugins` (MCP), and `modesty-core` KV-prefix preservation remain untouched in behavior.
- **No silent regressions:** Every wave runs `python3 scripts/ci_local.py --gates fmt,scripts,desktop,rust-test,clippy --offline`. GUI waves also run `python3 scripts/verify_desktop.py --mode headless --scenarios all` and keep WCAG 2.1 AA contrast (>= 4.5:1) across all 6 themes plus all M-01 `data-m01-*` hooks.
- **External client check before route deletion:** Before deleting any gateway route that has zero callers in `desktop/`, `web_ui.html`, `modesty-tui`, or `scripts/`, grep `~/ModestyApp` (iOS) on the Mac mini so mobile is never broken.
- **Formal proofs stay green:** Any edit to `modesty-jobs` runs TLC (`docs/formal/modesty_jobs.tla`); any edit to `modesty-effects` SSRF or `parallel_tools.rs` runs Kani.

## Proposed Architecture

Split the repo around three hard boundaries:
1. **Essential Harness Kernel (`crates/`):** Secrets, effects/audit, LLM/TIR wire client, trimmed turn loop and tool dispatch, MCP plugin host, single SQLite attention/session store, and a thin Axum gateway.
2. **Externalized Apps & Companions:** Move `modesty-hologram` and `modesty-agy-mcp` to standalone repos; move domain apps (`sites`, `excel`, `burrow`, `doc_reader`, optional `peers`) behind MCP plugins or opt-in Cargo features.
3. **Single Token-Driven Web GUI (`desktop/renderer/`):** Collapse 8,989 lines of theme-override CSS into pure token tables + M-01 components (~2,800 LOC), replace 7 copy-pasted JS side-panel modules with one shared drawer/list controller, and serve the same responsive renderer for both `modesty-desktop` and the mobile PWA (retiring `web_ui.html`).

---

## Phased Execution Plan

### Wave 1: Zero-Risk Dead Code & Temp-Debug Purge
**Estimated reduction:** ~5,500-6,500 LOC | **Effort:** 2-3 hours | **Risk:** Very Low

1. **Revert temporary debug scaffolding**
   - Drop or clean commit `9b777e90` (`/tui` temporary debug frame logging in `crates/modesty-gateways/src/routes/tui.rs`).
   - Remove the leftover `/* TEMP TEST: class+attribute selector, no media query */` block at `desktop/renderer/styles.css:8988-8989`.
   - Verify: `cargo test --workspace --offline && cd desktop && node check.mjs && node --test tests/*.test.mjs`.

2. **Delete dead morning-desk & speculate subsystem (~1,800 LOC)**
   - Confirmed zero callers across `desktop/`, `web_ui.html`, `modesty-tui`, and `scripts/`.
   - Remove `crates/modesty-core/src/desk.rs` (634 LOC) and `crates/modesty-gateways/src/routes/studio.rs` (709 LOC).
   - Remove `speculate_k_branches_with_opts` (343 LOC) and `apply_speculate_branch` (108 LOC) from `crates/modesty-core/src/runtime/mod.rs`.
   - Remove the 4 dead route registrations in `crates/modesty-gateways/src/lib.rs` and their obsolete unit tests in `crates/modesty-gateways/src/tests.rs`.
   - TDD cycle: delete tests for removed routes, verify `cargo test --workspace --offline` compiles and passes with zero unused warnings.

3. **Verify iOS callers, then prune unused gateway legacy bridges (~2,800 LOC)**
   - Audit `/api/excel`, `/api/burrow`, and `/api/artifacts` against `~/ModestyApp` on Mac mini.
   - For each confirmed unused route: remove `crates/modesty-gateways/src/excel.rs` (570 LOC), `crates/modesty-gateways/src/routes/burrow.rs` (991 LOC), and `crates/modesty-gateways/src/routes/artifacts.rs` (1,236 LOC) along with route wiring in `crates/modesty-gateways/src/lib.rs`.
   - Verify: `python3 scripts/ci_local.py --gates fmt,rust-test,clippy --offline`.

4. **Prune dead CSS for collapsed pre-M-01 chrome (~1,500-2,000 LOC)**
   - `styles.css:8136` already collapses the permanent sidebar and old topbar chrome across all themes.
   - Run a selector usage audit against `desktop/renderer/index.html`, `app.js`, and `modules/*.js` to list zero-hit CSS rules (old sidebar, morning-desk, sessions-watch, legacy dock/toolbar).
   - Remove confirmed unused blocks while keeping all `.m01-*` and active view selectors intact.
   - Verify: `cd desktop && node check.mjs && node --test tests/*.test.mjs` plus `python3 scripts/verify_desktop.py --mode headless --scenarios all`.

---

### Wave 2: Move Standalone Companions Out of the Harness Workspace
**Estimated reduction:** ~14,950 LOC removed from `~/modesty` | **Effort:** Half day | **Risk:** Low

1. **Extract `crates/modesty-hologram` (14,312 LOC) to its own repo**
   - Matches Jeff's rule that hologram is 100% standalone and never part of the harness.
   - Copy with git history (`git subtree split` or fresh repo) to a dedicated `modesty-hologram` repo, update `desktop/launch-hologram.sh` to point at its installed binary, and remove `crates/modesty-hologram` from root `Cargo.toml`.
   - Verify: `cargo test --workspace --offline && cargo clippy --workspace --all-targets --offline -- -D warnings`.

2. **Extract `crates/modesty-agy-mcp` (640 LOC) out of the workspace**
   - Move to its own standalone crate/repo or `tools/` outside default workspace members since it is an independent MCP stdio bridge.
   - Verify: workspace builds and tests pass faster with 13 crates instead of 15.

---

### Wave 3: Move Product Apps Out of Core/Gateway Into MCP Plugins
**Estimated reduction:** ~8,000-14,000 LOC out of core/gateway | **Effort:** 2-3 days | **Risk:** Medium

1. **Extract Tailscale Sites hosting (~4,300 LOC)**
   - Files: `crates/modesty-core/src/sites.rs` (2,934), `crates/modesty-core/src/runtime/tool_dispatch.rs` (`execute_tailscale_site_tool`, 232), `crates/modesty-gateways/src/routes/sites.rs` (262), `desktop/renderer/modules/sites-panel.js` (889).
   - Move static/reverse-proxy server supervision into a standalone MCP plugin/sidecar (`sites-mcp`) configured via `~/.modesty/plugins/sites.toml`.
   - Keep a thin generic MCP resource/status view in the GUI instead of a bespoke 889-line panel.
   - TDD cycle: write MCP contract tests for `sites-mcp` create/list/stop, swap live plugin in, verify parity, then remove `sites.rs` and `routes/sites.rs`.

2. **Consolidate overlapping document/preview routes (~2,000-2,600 LOC saved)**
   - Files: `crates/modesty-gateways/src/routes/preview.rs` (1,421), `crates/modesty-gateways/src/routes/sdoc.rs` (1,568), `crates/modesty-gateways/src/doc_reader.rs` (536).
   - Unify file preview and `.sdoc` rendering behind one small preview handler (~900 LOC), and delegate OCR/Office extraction to `anydoc-mcp` instead of maintaining a custom loopback OCR bridge in Rust.
   - Verify: `crates/modesty-gateways` preview/sdoc tests + desktop `document-reader` headless test.

3. **Feature-gate or externalize P2P Peers/Relay (~10,800 LOC optionalized)**
   - Files: `crates/modesty-peer` (3,442), `crates/modesty-relay` (3,156), `crates/modesty-core/src/peers.rs` (897), `crates/modesty-gateways/src/peers.rs` (1,255), `crates/modesty-gateways/src/peers_worker.rs` (1,271), `desktop/renderer/modules/peers-panel.js` (852).
   - Decision gate for Jeff: either (a) keep behind `--features peers` (off by default in slim builds) or (b) extract to a standalone `modesty-peer-mcp` sidecar so single-node installs compile and ship zero P2P code.

---

### Wave 4: Harness Core Refactor & Thin-Membrane Diet
**Estimated reduction:** ~10,000-14,000 LOC | **Effort:** 3-5 days | **Risk:** Medium-High (benchmark-gated)

1. **Decompose `run_rounds` (`crates/modesty-core/src/runtime/turn_loop.rs`, 2,349 LOC -> ~900 LOC across 5 modules)**
   - Split into focused, unit-testable units under `crates/modesty-core/src/runtime/loop_phases/`:
     - `prepare.rs`: prompt freeze, history fold, phatic/direct-vision fast paths.
     - `stream.rs`: single LLM/TIR round execution and stream event bridging.
     - `policy.rs`: minimal vs full harness nudges (`next_gate_nudge`, `next_epistemic_nudge`, budget caps) isolated behind one `TurnPolicy` trait so `HarnessMode::Minimal` (Freehand) runs with zero dead branches.
     - `tools.rs`: wave planning + approval + tool image extraction.
     - `finalize.rs`: session commit, RSI trace emission, usage accounting.
   - TDD cycle: extract pure functions first with existing `turn_loop.rs` unit tests + `tir_contract_tests.rs` green after every single move; then delete obsolete Qwen3/pre-Freehand coaching branches confirmed unnecessary by `mod264-bench`.

2. **Replace 899-line `try_execute_memory_tool` (`crates/modesty-core/src/runtime/tool_dispatch.rs`)**
   - Dispatch through a structured handler table keyed by `modesty_llm::builtin_tools::BuiltinTool` (already unified in PR `#77`), splitting each tool family into a 50-120 line module instead of one 899-line `match` function.
   - Keep strict `additionalProperties: false` key validation and `classify_tool_mutability` fail-closed tests green.

3. **Unify background execution primitives (~4,000-5,000 LOC saved)**
   - Current overlap: `modesty-jobs` (5,877), `subagents/` (3,451), `bg_tasks.rs` (462), `watchstander.rs` (2,553), `orders.rs` (968).
   - Fold `bg_tasks.rs` into the subagent/job runner as a lightweight non-LLM shell task kind.
   - Deduplicate `watchstander.rs` + `orders.rs` + `decision.rs` (1,013) where Barbatos native TIR and `HarnessMode::Minimal` already own turn decisions.
   - Run TLC (`docs/formal/modesty_jobs.tla`) if any `modesty-jobs` state transition is touched.

4. **Unify attention/inbox SQLite tables (~600 LOC saved)**
   - Merge `store/todos.rs` (141), `store/loops.rs` (419), and `store/sentinel.rs` (433) into one `store/attention.rs` (~350 LOC) with a single typed `attention_items` table (`kind IN ('todo', 'loop', 'sentinel')`) and a clean forward migration using `migrate_add_column`.

5. **Consolidate self-update & senses (~1,500-2,000 LOC saved)**
   - Merge `github_update.rs` (1,658) and `updates.rs` (538) into one compact updater (~800 LOC).
   - Trim unused hardware/telemetry probes in `crates/modesty-core/src/senses/` (2,273 LOC) while keeping `firewall.rs` and active `chronoception` intact.

---

### Wave 5: Massive Desktop GUI Code Reduction (`desktop/` 32,525 LOC -> ~11,000 LOC)
**Estimated reduction:** ~18,000-21,000 LOC (~65% cut in `desktop/`) | **Effort:** 3-5 days | **Risk:** Medium (visually verified)

1. **CSS Token Refactor (`desktop/renderer/styles.css` 8,989 LOC -> ~2,500-3,000 LOC, ~6,000 LOC saved)**
   - **Root cause of bloat:** `styles.css` currently repeats layout and component rules per theme (`191` `[data-theme="instrument"]` blocks, `115` `rack`, `115` `nocturne`) plus layers of legacy sidebar/dock rules overridden at line 8136.
   - **Refactor:**
     - Split CSS logically (or keep one clean concatenated file if zero-build single-file is preferred) into 4 clean sections:
       1. `tokens`: ~50 semantic CSS custom properties per theme (`rack`, `nocturne`, `nocturne-paper`, `instrument`, `daylight`, `oled`). Zero layout rules inside theme blocks.
       2. `layout`: workspace, chat stream, markdown/code, floating composer, split-chat.
       3. `m01`: machined rectangular keycaps, exploding cartridges, C1 Silk Ribbon Cascade, OLED telemetry well, `prefers-reduced-motion`.
       4. `overlays`: unified modal, omnibox, generic side-panel drawer.
   - **Verification:** `cd desktop && node check.mjs && node --test tests/*.test.mjs` (balanced braces + WCAG 2.1 AA contrast >= 4.5:1 across all 6 themes) + `python3 scripts/verify_desktop.py --mode headless --scenarios all` + `vision_analyze` inspection of all 6 themes + `--mode webkit` GPU/idle CPU check.

2. **Split & slim `desktop/renderer/app.js` (5,252 LOC -> ~2,200 LOC, ~3,000 LOC saved)**
   - Break 112 top-level functions into 4 clean modules (`api-client.js`, `session-store.js`, `sse-stream.js`, `chat-renderer.js`).
   - Delete dead DOM wiring for removed sidebar/dock controls and redundant state-polling loops already covered by SSE.
   - Keep all `desktop/tests/*.test.mjs` contracts passing.

3. **Replace 7 copy-pasted side-panel modules with ONE shared `PanelShell` controller (~4,000 LOC saved)**
   - Current panels: `subagents-panel.js` (1,271), `connectors-panel.js` (1,048), `sites-panel.js` (889), `peers-panel.js` (852), `build-watch-panel.js` (719), `jobs-panel.js` (509), `updates-panel.js` (346) = **5,634 LOC** of near-identical fetch, poll, filter, empty-state, toast, and drawer DOM code.
   - Create `modules/panel-shell.js` (~250 LOC) providing declarative table/card rendering, polling lifecycle, action buttons, and error states.
   - Rewrite each active panel as a 100-200 line data/action descriptor (and drop panels whose backend moved to generic MCP).

4. **Trim legacy enhancement modules & deduplicate `widget/` (~3,500 LOC saved)**
   - Audit `nocturne-upgrades.js` (1,265) and `harness-ergonomics.js` (1,100): fold surviving features (effort pill, favorites picker, jump-to-latest) into `chat-renderer.js` / `m01-pill-theme.js` and delete superseded chrome patches.
   - Share theme token CSS and SSE client between `desktop/renderer/` and `desktop/widget/` (2,306 LOC -> ~800 LOC).

---

### Wave 6: Unify Desktop WebView & Mobile PWA
**Estimated reduction:** ~3,618 LOC | **Effort:** 2 days | **Risk:** Medium

1. **Retire `crates/modesty-gateways/assets/web_ui.html` (3,618 LOC)**
   - Serve the slimmed `desktop/renderer/` directly from `modesty-gateways` (embedded via `include_dir!` or served from disk in dev) with responsive mobile CSS rules and the existing `/manifest.webmanifest` + `/sw.js` + cookie auth flow.
   - Eliminates maintaining two separate HTML/CSS/JS chat frontends for every future feature.
   - Verify: test both `modesty-desktop` (`modesty://` custom protocol) and mobile viewport over `http://127.0.0.1:8790/` in headless Chrome.

---

## Summary Impact Table

| Wave | Scope | Est. LOC Cut / Extracted | Cumulative Remaining |
|---|---|---:|---:|
| Baseline | Current `fleet/live` | 0 | ~173,054 |
| Wave 1 | Dead code, temp debug, unused routes & dead CSS | -6,000 | ~167,000 |
| Wave 2 | Externalize `modesty-hologram` + `modesty-agy-mcp` | -14,950 | ~152,000 |
| Wave 3 | Extract `sites`, consolidate preview/sdoc, gate `peers` | -12,000 | ~140,000 |
| Wave 4 | Split `run_rounds`/`tool_dispatch`, unify jobs/attention/updates | -12,000 | ~128,000 |
| Wave 5 | Token-only `styles.css`, modular `app.js`, unified `PanelShell`, shared `widget` | -20,000 | ~108,000 |
| Wave 6 | Retire duplicate `web_ui.html` PWA | -3,618 | **~104,400** (or **~93,500** if `peers` extracted) |

## Risks, Tradeoffs & Open Questions
1. **iOS `ModestyApp` route dependencies:** Must grep `~/ModestyApp` on Mac mini before deleting `/api/excel`, `/api/burrow`, or `/api/artifacts` in Wave 1.
2. **Peers/Relay (`~10.8K LOC`):** Should `modesty-peer` + `modesty-relay` stay behind an opt-in Cargo feature or move out to a standalone MCP plugin/repo?
3. **CSS single-file vs multi-file:** `desktop/renderer/` currently has zero bundler and loads one `styles.css`. Splitting into 4 `@import` or `<link>` stylesheets (`tokens.css`, `layout.css`, `m01.css`, `overlays.css`) keeps zero-build while staying readable, as long as `desktop/check.mjs` checks all 4 files.
4. **Live rollout discipline:** Never mutate the running `modesty.service` binary or dirty `~/modesty` without backing up `~/.local/bin/modesty` and `~/.local/bin/modesty-desktop` and passing `ci_local.py` + `verify_desktop.py` first.
