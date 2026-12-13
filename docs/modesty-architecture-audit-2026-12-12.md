# Modesty Architecture & Throughput Audit (2026-12-12)

This document consolidates the architecture audit of `~/modesty` (`~128K` Rust LOC across 15 workspace crates plus `desktop/`): what exists today, where needless or overlapping parts have accumulated, and how to improve plumbing and piping throughput end to end.

Interactive 3D companion: `docs/modesty-architecture-3d.html`

---

## 1. Current Codebase Inventory

### Rust Workspace Crates (`crates/`)

| Crate | Files | Rust LOC | Role |
|---|---:|---:|---|
| `modesty-core` | 42 | 41,906 | Runtime loop, scopes, history/KV fold, watchstander, sites, subagents, senses, SQLite store |
| `modesty-gateways` | 23 | 22,220 | Axum HTTP/SSE `:8790`, Telegram/Discord/SMS, OAuth, connectors, peers, Excel, OCR, `.sdoc`, PWA |
| `modesty-tui` | 7 | 11,037 | Ratatui terminal cockpit |
| `modesty-hologram` | 10 | 9,687 | Standalone OpenGL 3.3 + SDL3 translucent mouse desktop mascot (`libc` only) |
| `modesty-llm` | 15 | 6,944 | `BasaltClient`, borrowed SSE parser, zero-regex `TirEventParser`, tool adaptation |
| `modesty-effects` | 1 | 5,938 | Policy gate (`Auto`/`Confirm`/`Deny`), SSRF IP guard, atomic diff rollback, SHA-256 `audit.db` |
| `modesty-jobs` | 1 | 5,877 | Append-only journaled long-running jobs with lease fencing and Verifier role |
| `modesty-cli` | 4 | 3,931 | CLI entrypoint with lazy Tokio initialization |
| `modesty-peer` | 7 | 3,443 | E2E encrypted P-256 + XChaCha20-Poly1305 P2P messaging primitives |
| `modesty-rsi` | 1 | 2,217 | Zero-PII turn traces, regression auto-tagging, prioritized JSONL export |
| `modesty-plugins` | 1 | 2,123 | Concurrent MCP stdio + Streamable HTTP server registry |
| `modesty-relay` | 4 | 1,879 | Standalone zero-knowledge HTTP/SSE P2P mailbox relay |
| `modesty-secrets` | 1 | 1,340 | `XChaCha20-Poly1305` + `Argon2id` vault, zeroization, zero-regex `SecretRedactor` |
| `modesty-desktop` | 1 | 1,054 | Native 1.1 MB Rust `tao` + `wry` WebView desktop shell (plus `--widget` mode) |
| `modesty-agy-mcp` | 1 | 640 | Standalone single-file Rust MCP stdio delegate for stock `agy -p` |

### Top-Level Directories (excluding `.git` and `target`)

| Directory | Files | Size | Notes |
|---|---:|---:|---|
| `desktop/` | 604 | ~296 MB | **290 MB** is leftover Electron `node_modules/` |
| `reports/` | 26 | 5.5 MB | Historical benchmark HTML/MP4 reports |
| `crates/` | 146 | 4.9 MB | Rust workspace source |
| `scripts/` | 40 | 875 KB | Operational & benchmark scripts |
| `docs/` | 12 | 554 KB | Specs, briefs, architecture HTML/3D viewer |
| `deploy/` | 27 | 78 KB | Deployment configs |

---

## 2. Needless, Orphaned & Overlapping Parts

### Tier 1 — Immediate Dead Weight (Zero Behavioral Loss)

1. **Leftover Electron `desktop/node_modules/` (~290 MB)**
   - `crates/modesty-desktop` replaced the 302 MB Electron shell with a 1.1 MB native Rust `tao` + `wry` binary (commit `dc254ab`).
   - `desktop/node_modules/` still contains `electron`, `@electron`, `@electron-internal`, and `undici` (~98% of the `desktop/` folder on disk).
2. **Orphaned Desktop Renderer JS Modules (65 KB)**
   - `desktop/renderer/modules/morning-desk.js` (36 KB) and `desktop/renderer/modules/sessions-watch.js` (29 KB) are not referenced by `desktop/renderer/index.html` or `desktop/renderer/app.js`.
3. **Half-Removed Backend Routes Behind Those Dead Panels (~53 KB)**
   - `crates/modesty-core/src/desk.rs` (20 KB) and the `speculate`, `morning-desk`, `refresh-bng`, and `proposals` handlers in `crates/modesty-gateways/src/routes/studio.rs` (33 KB) are only called by the orphaned JS files and unit tests.
   - Note: `crates/modesty-core/src/watchstander.rs` still writes `SentinelCase` rows (`ingest_sentinel_case`), so sentinel storage should only be kept if a live UI surface consumes it.
4. **Stale Architecture Docs**
   - `ARCHITECTURE.md`, `SELF_MAP.md`, and `docs/modesty-architecture.html` still describe 8 crates and Electron while the workspace has 15 crates and `modesty-desktop`.

---

### Tier 2 — Overlapping Background-Work & Proactivity Systems (~11K+ LOC)

Six overlapping mechanisms currently track or execute out-of-band work:

1. `crates/modesty-jobs/src/lib.rs` (5,877 LOC) — durable journaled long-running jobs
2. `crates/modesty-core/src/subagents/` (128 KB) — background worker agents
3. `crates/modesty-core/src/bg_tasks.rs` (16 KB) — background shell tasks
4. `crates/modesty-core/src/watchstander.rs` (104 KB) + `crates/modesty-core/src/orders.rs` (34 KB) — ambient autonomous loop + standing orders
5. Three separate "needs attention" SQLite repositories:
   - `crates/modesty-core/src/store/loops.rs` (16 KB)
   - `crates/modesty-core/src/store/sentinel.rs` (17 KB)
   - `crates/modesty-core/src/store/todos.rs` (5 KB)
6. `crates/modesty-core/src/senses/` (106 KB) — chronoception, proprioception, and honesty firewall

**Simplification target:**
- Consolidate `bg_tasks` + `subagents` + `modesty-jobs` onto **one unified task/job execution primitive** with optional durability/journaling.
- Consolidate `todos` + `open_loops` + `sentinel_cases` into **one unified attention/inbox table** with typed categories.

---

### Tier 3 — Product-Specific Features Hardcoded Into Core & Gateway

Because Modesty already ships an MCP plugin registry (`modesty-plugins`), embedding bespoke apps inside the core runtime and gateway undermines the "thin outer membrane" architecture:

- **Tailscale Site Hosting inside `modesty-core`:**
  - `crates/modesty-core/src/sites.rs` (**106 KB**) + `crates/modesty-gateways/src/routes/sites.rs` (8 KB) + `desktop/renderer/modules/sites-panel.js` (38 KB).
  - A full static/reverse-proxy server supervisor does not belong in the core LLM runtime; move it to an MCP plugin or sidecar.
- **Legacy Hermes Bridges inside `modesty-gateways`:**
  - `crates/modesty-gateways/src/excel.rs` (20 KB) — `hermes-excel-sidecar` adapter.
  - `crates/modesty-gateways/src/doc_reader.rs` (18 KB) — Windows OCR loopback bridge.
- **SSH Jump Discovery inside `modesty-gateways`:**
  - `crates/modesty-gateways/src/routes/burrow.rs` (34 KB).
- **Three Overlapping Document/Preview Pipelines (153 KB combined):**
  - `crates/modesty-gateways/src/routes/preview.rs` (50 KB)
  - `crates/modesty-gateways/src/routes/artifacts.rs` (43 KB)
  - `crates/modesty-gateways/src/routes/sdoc.rs` (60 KB)

---

### Tier 4 — Duplicate Web Frontends & Standalone Companion Crates

- **Two Parallel HTML/JS Frontends:**
  - `desktop/renderer/` (~1.1 MB across `index.html`, `styles.css`, `app.js`, and 17 loaded modules)
  - `crates/modesty-gateways/assets/web_ui.html` (169 KB monolithic embedded PWA)
  - Serving one responsive web bundle for both `modesty-desktop` WebView and the mobile PWA eliminates maintaining two web UIs for every feature.
- **Standalone Workspace Crates With Zero Core Dependents:**
  - `crates/modesty-hologram` (9,687 LOC) — completely independent OpenGL desktop companion; can live in its own repository or optional workspace.
  - `crates/modesty-agy-mcp` (640 LOC) — standalone MCP plugin binary.
  - `crates/modesty-peer` (3,443 LOC) + `crates/modesty-relay` (1,879 LOC) + gateway/core peer modules (`peers_worker.rs` 49 KB, `gateways/peers.rs` 41 KB, `core/peers.rs` 31 KB) — ~170 KB+ across 3 crates. Worth keeping in core only if multi-machine P2P agent federation is actively used.

### The Lean Essential Core
Stripped back to Modesty's real differentiator, the essential kernel is:
`modesty-secrets` → `modesty-effects` → `modesty-llm` → `modesty-core` (trimmed) → `modesty-plugins` → `modesty-gateways` (single shared web UI) + `modesty-rsi` + `modesty-cli` / `modesty-tui` / `modesty-desktop`.

---

## 3. Plumbing & Piping Throughput Improvements

Hot-path bottlenecks verified directly in the Rust source, ordered by throughput and tail-latency impact:

### 1. Micro-Batch & Bound the Token SSE Pipe
- **Where:**
  - `crates/modesty-gateways/src/attachments.rs:473` (`tokio::sync::mpsc::unbounded_channel::<StreamEvent>()`)
  - `crates/modesty-gateways/src/attachments.rs:514-530` (per-event `serde_json::to_string(&ev)` and individual Axum `Sse` frames)
  - `crates/modesty-llm/src/client.rs:1323-1345` & `1463-1473`
- **Problem:**
  - Every single token delta triggers a channel send, a heap `String` JSON serialization, an HTTP SSE chunk flush, and a WebView DOM update. At 150–300+ tok/s on Barbatos, this creates hundreds of tiny allocations and syscalls per second.
  - The unbounded channel allows slow/stalled mobile clients to grow memory indefinitely without backpressure.
  - `last_payload_at = Instant::now()` (`client.rs:1466`) executes on every SSE line instead of once per TCP chunk read.
- **Fix:**
  - Coalesce consecutive `ContentDelta` and `ReasoningDelta` events in the gateway SSE egress loop on a **16 ms (60 Hz) flush tick** (draining queued deltas via `try_recv()` and flushing immediately on control events like `ToolCallProgress`, `ApprovalRequired`, `Done`, `Error`). Reduces SSE frames, JSON serializations, and UI repaints by **5–10x** with zero perceived lag.
  - Switch to a bounded channel (e.g., 256–512 capacity) with delta merging under pressure.
  - Move `last_payload_at = Instant::now()` outside the inner `while` line-parsing loop in `client.rs` so it runs once per TCP chunk.

### 2. Eliminate Head-of-Line Locking in MCP Plugins
- **Where:**
  - `crates/modesty-plugins/src/lib.rs:1304-1311` (`call_tool_detached`)
  - `crates/modesty-plugins/src/lib.rs:453-457` (`McpStdioClient::call_tool`) & `502-509` (`McpHttpClient`)
- **Problem:**
  - Each plugin client is wrapped in `Arc<AsyncMutex<McpClient>>`, and `call_tool_detached` holds the exclusive lock across the **entire network/stdio RPC round-trip**. Even when `parallel_tools.rs` schedules read-only MCP calls in `ToolBatchWave::Parallel`, concurrent calls targeting the same plugin serialize one by one.
- **Fix:**
  - **`McpHttpClient`:** Drop the outer `AsyncMutex`. `reqwest::Client` is already `Clone + Sync` and multiplexes over HTTP/2; store `next_id` in an `AtomicU64` and guard only `session_id` with a `RwLock`.
  - **`McpStdioClient`:** Split into a multiplexed writer `mpsc` task and a dedicated stdout reader task that routes JSON-RPC responses by `id` into `HashMap<u64, oneshot::Sender<Value>>`, allowing multiple in-flight calls over a single stdio pipe.

### 3. Unlock True SQLite WAL Concurrency & Remove Async-Worker Stalls
- **Where:**
  - `crates/modesty-core/src/store/mod.rs:135-173` (`SessionStore` single `Arc<Mutex<Connection>>`)
  - `crates/modesty-effects/src/lib.rs:749-784` (`AuditLog::record`)
- **Problem:**
  - `SessionStore` enables SQLite `WAL` mode, then funnels **all reads and writes** through one `Arc<Mutex<Connection>>`, defeating WAL's concurrent-reader advantage (UI polling, FTS5 search, and watchstander sensors block behind writes).
  - `AuditLog::record` acquires a `std::sync::Mutex`, runs `BEGIN IMMEDIATE`, queries `SELECT entry_hash ... ORDER BY rowid DESC LIMIT 1`, hashes, inserts, and commits **synchronously on Tokio async worker threads**.
- **Fix:**
  - Split `SessionStore` into **1 dedicated single-thread writer actor** (accepting write ops over a channel and batching commits when queued) + **2–4 read-only connections** (`SQLITE_OPEN_READ_ONLY`) for zero-contention WAL reads.
  - Move `AuditLog::record` onto a dedicated single-thread writer actor that **caches `prev_hash` in memory**, removing both the Tokio-worker stall and the redundant `SELECT` per audit write.

### 4. Cut Per-Round Serialization, Cloning & TTFT Overhead
- **Where:**
  - `crates/modesty-core/src/runtime/turn_loop.rs:1135-1142` (full `messages.clone()` to strip `reasoning_content`)
  - `crates/modesty-llm/src/sse.rs:19-44` (`ChatCompletionPayload<'a>` re-serializing `tools: &[Value]` every round)
  - `crates/modesty-gateways/src/attachments.rs:453-457` (unconditional `spawn_blocking` for attachments)
  - `crates/modesty-llm/src/client.rs:1396-1419` (`detect_stream_repetition_loop` every 128/256 bytes)
- **Fix:**
  - Replace full `messages.clone()` when stripping reasoning with a zero-copy borrowed serialization wrapper (`BorrowedChatMessage<'a>` with a `strip_reasoning: bool` flag).
  - Pre-serialize the frozen per-turn tool schema array once into `Box<serde_json::value::RawValue>` so each round copies pre-encoded JSON bytes instead of walking `serde_json::Value` trees.
  - Short-circuit `spawn_blocking(persist_uploaded_attachments)` in `api_chat` when `images.is_empty() && files.is_empty()`, shaving latency directly off time-to-first-token (TTFT).
  - Restrict `detect_stream_repetition_loop` to a fixed trailing window (e.g., last 4–8 KB) at a 512–1024 byte cadence so long generations stay strictly `O(1)` per chunk.

### 5. Parallelize Disjoint File Writes & Trim Local Loopback TCP Hops
- **Where:**
  - `crates/modesty-core/src/parallel_tools.rs:59-91`
  - Local transport path: `modesty-desktop` → `:8790` (`modesty-gateways`) → `:8010` (Door) → `:8012` (Barbatos)
- **Fix:**
  - `parallel_tools.rs` already computes `paths_overlap(a, b)`, but currently forces every `FileWrite` into `ToolBatchWave::Serial`. Allow auto-approved `FileWrite` calls targeting disjoint paths (`a.rs`, `b.rs`) to execute concurrently in a wave while keeping overlapping paths strictly serialized.
  - Support a **Unix Domain Socket** transport on Linux between `modesty-llm` and Door/Barbatos (and verify HTTP/1.1 keep-alive connection reuse after SSE `[DONE]`) to eliminate redundant kernel TCP loopback hops during high-frequency TIR streaming.

---

## 4. Recommended Execution Order

1. **Quick Cleanup (30 min):** Delete `desktop/node_modules/`, remove orphaned `morning-desk.js` / `sessions-watch.js`, and prune unused `speculate`/`morning-desk` endpoints once confirmed unneeded.
2. **Fast Plumbing Wins (half day):**
   - Short-circuit empty attachment `spawn_blocking` in `attachments.rs`.
   - Add 16 ms SSE delta coalescing + bounded channel in `attachments.rs`.
   - Zero-clone reasoning strip + `RawValue` frozen tool specs in `turn_loop.rs` / `modesty-llm`.
   - Move `AuditLog::record` onto a dedicated writer actor with in-memory `prev_hash` cache.
3. **Concurrency & Storage Upgrade (1–2 days):**
   - Split `SessionStore` into writer actor + read-only WAL pool.
   - Remove exclusive `AsyncMutex` head-of-line blocking from `McpHttpClient` and multiplex `McpStdioClient`.
   - Enable disjoint parallel `FileWrite` waves when auto-approved.
4. **Structural Trim (ongoing):**
   - Extract `sites.rs`, `excel.rs`, `doc_reader.rs`, and `burrow.rs` out of core/gateway into MCP plugins.
   - Unify `bg_tasks`/`subagents`/`modesty-jobs` and `todos`/`open_loops`/`sentinel_cases`.
   - Unify `desktop/renderer` and `web_ui.html` into one responsive web UI.
