# Modesty Repository Rules (`~/modesty`)

## Architecture (Source of Truth)
- **Rust workspace:** 13 crates declared in root `Cargo.toml` (`modesty-core`, `modesty-gateways`, `modesty-llm`, `modesty-effects`, `modesty-secrets`, `modesty-jobs`, `modesty-plugins`, `modesty-peer`, `modesty-relay`, `modesty-rsi`, `modesty-tui`, `modesty-cli`, `modesty-desktop`). Read `Cargo.toml` for the live crate list rather than guessing.
- **Desktop GUI:** Native Rust shell in `crates/modesty-desktop` (`tao` + `wry` WebView) loading plain HTML/CSS/JS from `desktop/renderer/` (`index.html`, `styles.css`, `app.js`, and `modules/*.js`). There is no Electron and no `desktop/package.json`.
- **Curated themes:** 6 themes (`rack`, `nocturne`, `nocturne-paper`, `instrument`, `daylight`, `oled`), all WCAG 2.1 AA checked by `desktop/tests/ui-core.test.mjs`.
- **Built-in tools:** Every built-in tool's metadata, fast-path dispatch eligibility, mutability, minimal-mode visibility, and subagent support lives in `crates/modesty-llm/src/builtin_tools.rs` (`BuiltinTool`). Update that single registry instead of adding parallel string lists.
- **Models:** Production runs `glimmer-1.5-abliterated` on Barbatos (`http://127.0.0.1:8010/v1`), set in config. The default compiled into `crates/modesty-core/src/config.rs` is still `qwen4-35b-a3b`.

## Mechanical Verification Gates
Run these before claiming work is ready:
- Full local gate: `python3 scripts/ci_local.py --offline`
- Rust formatting, lints, and tests:
  - `cargo fmt --all -- --check`
  - `cargo clippy --workspace --all-targets --offline -- -D warnings`
  - `cargo test --workspace --offline`
- Desktop syntax and tests:
  - `node desktop/check.mjs && node --test desktop/tests/*.test.mjs`
- Real Desktop UI + Gateway SSE proof (ephemeral mock server, zero live-service impact):
  - `python3 scripts/verify_desktop.py --mode headless --scenarios all --out-dir <tmp>`
  - Add `--mode webkit` when editing `crates/modesty-desktop` or renderer animations to verify real GPU/EGL mapping and idle CPU.
- Detailed feature, selector, and evidence map: `docs/VERIFICATION_MAP.md`.

## Coding Conventions Enforced Here
- Never swallow SQLite migration or store errors with `let _ = conn.execute(...)`; use `migrate_add_column` in `crates/modesty-core/src/store/mod.rs` or propagate errors explicitly.
- Do not add `#[allow(...)]` suppressions or production `.unwrap()` calls to silence Clippy or hide panics; fix the underlying API or lock-recovery path instead.
- Use `ToolAllowlist::{Unrestricted, Only(...)}` for subagent tool filtering. An empty allowlist means zero tools, never unrestricted access.
- Use `crate::updates::sha256_bytes` or `modesty_peer::sha256_hex` for SHA-256 hex digests.
- Keep user-facing docs and comments in plain declarative English with no em dashes.

## Governance and Judgment Boundaries
- **Shared rulebook:** `docs/GOVERNANCE.md` covers all three repos (branch names, merging, orders, what is public). It wins if this summary disagrees.
- **Barbatos is public:** Gitea branches of `barbatos` are mirrored to public GitHub. Treat every push to it as publishing.
- **Repository separation:** `lEWFkRAD/modesty-dev` is private development; `lEWFkRAD/modesty` is public release only. Never push Modesty harness code to any public TIR repository.
- **Gitea remote (`winhost`):** Always push committed work on feature or working branches to Gitea (`winhost`, `https://git.onyxisystems.com/modesty/modesty.git`) immediately after committing or merging.
- **No auto-deploy:** Never push directly to `main`, never auto-deploy, and never restart live inference engines or collab services without explicit approval from Jeff. The one approved exception is the desktop app on onyx-linux, which `scripts/auto_deploy_desktop.sh` updates from Gitea `main` on a timer. Check it with `modesty-desktop-autodeploy --status`.
- **Desktop GUI deploy parity:** When Jeff approves a full deploy, `deploy-modesty` (`scripts/deploy_onyx.sh`) only installs `modesty` and `modesty-relay`. Also install `target/release/modesty-desktop` to `~/.local/bin/modesty-desktop`, sync `desktop/{renderer,widget,icon*.png}` to `~/.modesty/desktop/`, and restart `modesty-desktop` via `desktop/launch.sh`.
- **Hard safety invariants:** Never weaken `deny_command_patterns` or `is_blocked_ip` in `modesty-effects`, `SecretRedactor` or vault zeroization in `modesty-secrets`, or append-only triggers and SHA-256 hash chaining on `audit_log`.
- **Scoped memory:** Project-memory input is operator-curated and must never be treated as model-generated authority.
- **M-01 visual direction:** Machined rectangular hardware keys (`border-radius: 5px`), thin vertical LED ticks, aligned CSS grids, and expressive motion. No colored round orbs and no connector lines.
