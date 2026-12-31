# Modesty Architecture

This document explains how Modesty's 13-crate Rust workspace, native Rust desktop shell, and embedded
iPhone PWA fit together, why each boundary exists, and what performance and safety invariants govern
changes. `Cargo.toml` is the authoritative crate inventory; desktop and runtime verification details
live in `docs/VERIFICATION_MAP.md`.

## Design Philosophy: Thin Outer Membrane

Traditional agent harnesses implement file reads, code search, math, and test sandboxes as outer HTTP
tool-calling loops. Every small read forces a full prompt re-submission and round-trip latency.

**Modesty separates cognition from side effects:**

- **Inner Loop (Engine / GPU):** When talking to a Basalt TIR v4 backend (`X-Basalt-TIR: kernel_merge`),
  read-only inspection (`fs_inspect`, `kb_recall`, `sys_probe`), computation (`python_calc`), and shadow
  testing (`sandbox_shell`, `sandbox_patch`, `sandbox_test`, `sandbox_diff`) happen inside a single GPU
  streaming turn.
- **Outer Membrane (Modesty in Rust):** Modesty handles everything that touches persistent state,
  credentials, or external networks: deterministic KV-prefix preservation, scope isolation, policy
  enforcement, cryptographic auditability, redaction, and telemetry.
- **Standard OpenAI Fallback:** Setting `tir_mode = "off"` runs Modesty against any standard
  OpenAI-compatible server (`vLLM`, `llama.cpp`, `SGLang`, cloud APIs) using Modesty's built-in outer tools.
- **Default Model:** The default model is `qwen4-35b-a3b` (`crates/modesty-core/src/config.rs`).

## Crate-by-Crate Breakdown

### 1. `modesty-secrets`
- **Encryption and Memory Hygiene:** `XChaCha20-Poly1305` authenticated encryption with random 24-byte
  nonces, a `0600` local keyfile (`~/.modesty/master.key`) or `Argon2id` passphrase derivation, atomic
  writes, and volatile zeroization on drop, overwrite, removal, and save.
- **Scoped Handles:** Plugins and gateways reference secrets via `secret://<scope>/<name>` and resolve
  only scopes explicitly listed in their manifest's `secret_scopes`.
- **Zero-Regex `SecretRedactor`:** A single-pass pure-Rust byte scanner scrubs vault literals and standard
  credential formats. Clean strings use a zero-allocation `Cow::Borrowed` fast path. The redactor is
  shared behind `Arc<RwLock<SecretRedactor>>` across `ModestyRuntime` and `EffectEngine`.

### 2. `modesty-effects`
- **Policy Evaluation:** Every mutating tool call maps to an `EffectRequest` evaluated into `Auto`,
  `Confirm`, or `Deny`.
- **Hard-Deny Precedence:** `deny_command_patterns` are checked case-insensitively before any
  other rule, against the command as written and as the shell would read it
  (`command_rules.rs`). A rule such as `rm -rf /` covers every way to delete a folder
  (`folder_deletes.rs`). Job steps are checked when a job is created or amended.
- **Ask-first commands:** `confirm_command_patterns` always evaluates to `Confirm`, whatever
  auto-approve says, and is refused where nobody can answer. For a folder delete the question
  lists the folders and their sizes (`delete_card.rs`), scratch folders in `/tmp` need no
  question, and wiping a home folder, a drive or a system folder stays `Deny`.
- **A refused delete stays refused:** The folder is remembered per chat (`kept.rs`) until the user
  writes again. Any other command that takes something from it is refused without a second question.
- **`Confirm` always asks:** Auto-approve is a shortcut that sets file writes, shell commands and
  connector writes to `Auto`. Nothing overrides a decision afterwards, in the main turn, subagents,
  background tasks, peers or Telegram.
- **SSRF Guard (`is_blocked_ip`):** Blocks outbound fetches to loopback, RFC1918 private ranges, CGNAT,
  link-local and cloud metadata addresses, IPv6 ULA, and IPv4-mapped IPv6 private addresses.
- **Atomic Unified-Diff Applier:** Validates every target path against `..` traversal, absolute paths,
  and canonicalized symlink escapes outside `repo_dir`; snapshots originals into `~/.modesty/backups/`;
  and rolls back written files if any write fails.
- **Tamper-Evident Append-Only Audit Log:** SQLite database (`~/.modesty/audit.db`) in `WAL` mode with
  `BEFORE UPDATE` and `BEFORE DELETE` triggers that abort plus per-row SHA-256 hash chaining verified by
  `AuditLog::verify_chain()` (`POST /api/audit/verify`).

### 3. `modesty-llm`
- Shared LLM wire client, provider adaptation, SSE and TIR event parsing, and transport traits.
- `BasaltClient` sends borrowed payloads, parses SSE frames with borrowed deserialization, uses
  `tcp_nodelay(true)` keep-alive connections, and caches Basalt kernel headers and `/status` responses.

### 4. `modesty-core`
- **Sovereign Workspace Scopes:** Separates workflows (`code`, `accounting`, `ops`, `personal`) with
  per-scope root confinement, persona defaults, and `no_rsi_export = true` zero-PII enforcement.
- **Zero-Regex `TirEventParser`:** Scans streaming `reasoning_content` for TIR hop lines and KV events.
- **KV Prefix Cache Preservation:** `compose_system_prompt()` hot-loads `SOUL.md`, `USER.md`, and
  `MEMORY.md` once at turn start and freezes the prompt across tool rounds;
  `strip_completed_turns_ephemera()` keeps the active turn verbatim and removes prior turns' images and
  reasoning. Glimmer keeps its old reasoning, because its engine renders it: removing it would change the
  prompt and force a full re-read. When the context gets tight, old reasoning is dropped first, all at once.
- **Durable SQLite WAL Session Store:** Session history is committed atomically to
  `~/.modesty/sessions.db` with FTS5 search. The store also persists sentinels, open loops, todos, and
  subagent runs. Schema migrations tolerate only duplicate-column errors and propagate real failures.
- **Parallel Tool Execution and Harness Ergonomics:** Independent tool calls execute concurrently
  while preserving ordering; supports background tasks, checkpoints, AskUser pauses, and session todos.
- **Subagents and Personas:** Durable subagent delegation with live streaming and built-in personas.

### 5. `modesty-plugins`
- Discovers TOML manifests in `~/.modesty/plugins/`, spawns enabled stdio and Streamable HTTP MCP
  servers concurrently, resolves only authorized `secret_scopes`, and exposes tools as
  `mcp__<plugin>__<tool>`.
- Owns the MCP OAuth 2.1 + PKCE connector flow used by the gateways.

### 6. `modesty-rsi`
- Stores scrubbed, zero-PII `TurnTrace` rows in `~/.modesty/rsi.db`, skipping scopes with
  `no_rsi_export = true`.
- Tags anomalies (`tir_bypass_burst`, `tir_error_retry`, `low_decode_tps`, `kv_rollback_spike`),
  computes TIR efficiency and KV cache hit scorecards, and streams prioritized JSONL exports.

### 7. `modesty-jobs`
- Durable long-running jobs with fenced leases, phase narratives, and crash-resumable state.

### 8. `modesty-peer` and `modesty-relay`
- `modesty-peer` provides end-to-end encrypted peer-to-peer agent messaging primitives and a local
  SQLite store.
- `modesty-relay` is the zero-knowledge HTTP/SSE mailbox relay.

### 9. `modesty-gateways`
- **Hardened Axum HTTP/SSE API (`127.0.0.1:8790`):** Powers the native Desktop UI, embedded iPhone PWA,
  and API clients. Includes constant-time token verification (`gateway_auth`, see `SECURITY.md`),
  cookie login/logout, CSRF and Host/Origin guards, session CRUD, SSE chat, approvals, tasks, checkpoints, todos, settings, memory,
  secrets, plugins, audit, RSI, sentinels, proposals, and peer routes.
- **OpenAI Compatibility:** `GET /v1/models` and `POST /v1/chat/completions` (streaming SSE `stream: true` and non-streaming, caller `model` & `max_tokens` overrides, per-request session isolation).
- **Client Diagnostics:** `POST /api/client-diagnostics` stores client crash JSON verbatim for mobile/desktop triage.
- **Messaging Gateways:** Telegram long-polling bot, Discord channel poller, and fail-closed
  HMAC-SHA1-verified Twilio SMS webhook.
- **Embedded Mobile PWA:** Self-contained single-page PWA served with `/manifest.webmanifest`, `/sw.js`,
  cookie auth, and voice STT/TTS routes.

### 10. `modesty-tui`
- Native Ratatui terminal cockpit (`modesty tui`) with 7 true-color themes, mouse-drag text selection
  with clipboard copy, multiline input, model and session pickers, collapsible telemetry sidebar,
  Markdown rendering, stream cancellation, and approval modal.
- Terminal state is restored on drop, panic, and termination signals.

### 11. `modesty-cli`
- Parses arguments synchronously before creating any Tokio runtime.
- Pure sync subcommands spawn zero Tokio threads; interactive and one-shot subcommands use a
  single-threaded runtime; `modesty serve` runs a multi-worker runtime.

### 12. `modesty-desktop`
- Native Rust WebView shell built on `tao` and `wry`. It serves `desktop/renderer/index.html` and
  `desktop/widget/widget.html` over the `modesty://` custom protocol.
- Injects `bridge.js` for IPC, validates IPC senders, loads window icons from `desktop/`, and
  canonicalizes local file preview paths against allowed roots.
- Supports normal window mode and a floating widget mode (`--widget`).
- The shell is native Rust with no separate browser runtime, no `main.js`, and no `preload.js`.

### 13. Desktop GUI (`desktop/`)
- Zero-build vanilla HTML, CSS, and JavaScript renderer in `desktop/renderer/` plus the floating widget
  in `desktop/widget/`.
- Ships 10 curated themes: `rack` (default), `nocturne`, `nocturne-paper`, `instrument`, `daylight`,
  `rose`, `sage`, `classic-light`, `oled`, and `m01-pill` (with per-theme fonts, post-FX stack, and
  a dedicated Appearance settings page).
- Connects directly to `modesty serve` (`127.0.0.1:8790`) and auto-spawns `target/release/modesty serve`
  if not running.
- Enforces a Content Security Policy, sandboxed previews, and path confinement on local previews in the
  native shell.
- M-01 visual rule: machined rectangles only. No orbs, glowing blobs, or connector lines.
