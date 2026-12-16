# Contributing to Modesty

Thank you for your interest in contributing to **Modesty**. Modesty is designed to stay small, fast,
auditable, and reliable as the outer membrane for Tool-Integrated Reasoning (TIR) engines and local
coding agents.

## Guiding Principles

1. **Keep It Lightweight:** Prefer clean standard-library Rust over heavy crates such as regex engines
   or proc-macro-heavy frameworks. The default model is `qwen4-35b-a3b`.
2. **Protect the Hot Path:** SSE streaming, TIR event parsing, and output redaction run on every
   streamed token or tool output. Prefer zero-copy borrowed deserialization, `Cow`, and single-pass scans.
3. **Zero Build Step for Desktop UI:** `desktop/renderer/` and `desktop/widget/` are pure HTML/CSS/JS
   loaded by the native Rust WebView shell (`crates/modesty-desktop`, built on `tao` and `wry`). There is
   no separate browser runtime. Contributors can inspect, syntax-check, and iterate in milliseconds.
4. **Respect M-01 Visual Rules:** The desktop UI uses machined rectangles and 6 curated themes
   (`rack`, `nocturne`, `nocturne-paper`, `instrument`, `daylight`, `oled`). Do not add orbs, glowing
   blobs, or connector lines.
5. **Never Break Safety Invariants:** Every PR is checked against Modesty's hard safety invariants.

## Hard Safety Invariants (Non-Negotiable)

Pull requests **must never**:
- Weaken, bypass, or remove `deny_command_patterns` in `crates/modesty-effects` (hard-deny rules must
  apply even in `--auto-approve`, `--yolo`, and gateway auto-modes).
- Disable or weaken `SecretRedactor`, or expose raw secret values from `vault.enc` into LLM context,
  HTTP GET responses, audit logs, or RSI traces.
- Drop or weaken the SQLite append-only triggers on `audit_log` in `crates/modesty-effects`.
- Bypass canonicalized symlink-escape validation in `apply_unified_diff`.
- Push harness code to the public TIR repository, auto-deploy, or restart inference engines without
  explicit operator approval.

## Local Development Setup

### Prerequisites
- Rust toolchain `1.80+` (`rustfmt`, `clippy`, `cargo`)
- Node.js `20+` for desktop syntax checks and node tests
- A WebView runtime supported by `tao` and `wry` for building `modesty-desktop`

### Running Checks Locally

Before opening a pull request, run:

```bash
# 1. Formatting
cargo fmt --all -- --check

# 2. Lints (zero warnings)
cargo clippy --workspace --all-targets --offline -- -D warnings

# 3. Full Rust unit and integration tests
cargo test --workspace --offline

# 4. Desktop syntax check and node tests
node desktop/check.mjs && node --test desktop/tests/*.test.mjs

# 5. Full local CI gate
python3 scripts/ci_local.py --offline
```

## Project Layout

Modesty is a 15-crate Rust workspace. `Cargo.toml` is the authoritative crate inventory.

- `crates/modesty-secrets`: encrypted vault (`vault.enc`) and zero-regex `SecretRedactor`
- `crates/modesty-effects`: policy engine, atomic verified-diff applier, append-only SQLite audit log
- `crates/modesty-core`: runtime, Basalt SSE/TIR client, SQLite WAL+FTS5 store, outer KV-fold, personas
- `crates/modesty-llm`: shared LLM wire client, provider adaptation, SSE/TIR parsing, transport traits
- `crates/modesty-jobs`: durable long-running jobs with fenced leases
- `crates/modesty-rsi`: zero-PII RSI telemetry, anomaly classification, JSONL export
- `crates/modesty-plugins`: parallel MCP client (stdio and Streamable HTTP) and OAuth connector flow
- `crates/modesty-gateways`: Axum HTTP/SSE API, OpenAI-compatible routes, web UI, Telegram/Discord/SMS
- `crates/modesty-tui`: native Ratatui terminal cockpit
- `crates/modesty-cli`: CLI entrypoint with lazy Tokio runtime startup
- `crates/modesty-peer`: encrypted peer-to-peer agent messaging primitives
- `crates/modesty-relay`: zero-knowledge HTTP/SSE mailbox relay
- `crates/modesty-agy-mcp`: MCP stdio plugin bridging the Antigravity CLI
- `crates/modesty-hologram`: native Rust 3D mouse hologram binary
- `crates/modesty-desktop`: native Rust WebView desktop shell (`tao` and `wry`)
- `desktop/`: zero-build vanilla HTML/CSS/JS renderer and floating widget with 6 curated themes

## Pull Request Process

1. **Branch:** Create a focused branch from `main` named for the owner: `jeff/<slug>`, `nicho/<slug>` or `glizzy/<slug>` (e.g. `nicho/3090-prefill`). No direct pushes to `main` — every change lands through a PR, squash-merged, with CI green. The full rules live in [docs/GOVERNANCE.md](docs/GOVERNANCE.md).
2. **Small, Focused Diffs:** Keep each PR scoped to one feature, bug fix, or optimization.
3. **Add Tests:** New behavior and bug fixes must include unit or integration tests. If optimizing a
   hot path or binary size, include before and after measurements in the PR description.
4. **Conventional Commits:** Prefer clear prefixes (`feat:`, `fix:`, `perf:`, `docs:`, `refactor:`,
   `test:`, `ci:`).
5. **Review:** Ensure CI passes cleanly (fmt, clippy, Rust tests, desktop check and node tests, and the
   local CI gate).

## Reporting Bugs and Requesting Features

- Use the [Bug Report](.github/ISSUE_TEMPLATE/bug_report.md) or [Feature Request](.github/ISSUE_TEMPLATE/feature_request.md)
  templates.
- For security vulnerabilities, **do not** open a public issue. Follow [SECURITY.md](SECURITY.md).
