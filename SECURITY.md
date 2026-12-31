# Security Policy

## Security Architecture and Hard Invariants

Modesty is a local-first AI agent harness and native desktop client that executes filesystem edits, shell commands, and MCP connector tools under defense-in-depth controls enforced in Rust:

1. **Native Desktop WebView Shell (`crates/modesty-desktop`):**
   - Built on native Rust `tao` windowing and `wry` platform WebView (WebKitGTK on Linux, WebView2 on Windows, WKWebView on macOS), serving bundled renderer assets locally over the custom `modesty://` protocol.
   - Enforces a strict Content Security Policy (CSP) blocking remote script execution and `eval`.
   - Renders inline HTML and SVG previews inside sandboxed `<iframe sandbox="allow-scripts">` frames without `allow-same-origin`.
   - Restricts native file-open requests to allowlisted extensions and blocks access to sensitive credential directories (`is_sensitive_home_path`).
   - Enforces default-deny / explicit user-consent gating for camera and microphone permissions.

2. **Encrypted Secrets Vault (`modesty-secrets`):**
   - Stores credentials encrypted at rest in `~/.modesty/vault.enc` using `XChaCha20-Poly1305` with a `0600` local keyfile (`master.key`) or an Argon2id-derived passphrase key, with key material zeroized on drop.
   - Connectors and MCP plugins receive only explicitly declared `secret_scopes` via `secret://<scope>/<name>` handles.
   - `GET /api/secrets` returns handle names only and never exposes raw secret values.

3. **Automatic Output Redaction (`SecretRedactor`):**
   - Vault secret values (`>= 6` characters) and built-in credential patterns (`sk-...`, `ghp_...`, `xox[baprs]-...`, `Bearer ...`, PEM private keys) are scrubbed to `[REDACTED]` before entering model history, tool outcomes, `audit.db`, `rsi.db`, diagnostics, or external memory retains.

4. **Tiered Effect Policy, SSRF Guard, and Append-Only Audit Log (`modesty-effects`):**
   - Hard-deny patterns (`rm -rf /`, `mkfs`, `dd if=`, fork bombs, `shutdown`, `reboot`, plus configured `deny_command_patterns`) always evaluate to `EffectDecision::Deny`, even when auto-approve mode is enabled.
   - A rule of the form `rm -rf <path>` covers every way to delete a folder below that path: other `rm` options, `cd` first, variables, loops, `ssh`, `xargs`, `find -delete`, `find -exec rm`, Python and Node. It does not cover single files, scripts on disk, or Windows paths. `rm -rf /` leaves scratch folders inside `/tmp` alone unless the command is written exactly like the rule.
   - A command is matched as written and again with its quotes, escapes, own variables and base64 undone, so `re''boot` counts as `reboot`. Steps of background jobs are checked too. This stops a blocked command from being reworded; it is not a sandbox, and a script file that contains the command is not seen.
   - `confirm_command_patterns` is matched the same way and always asks first, even with auto-approve on. Where nobody can answer (job steps, hosted sites, standing orders) such a command is refused. A pattern in both lists stays denied.
   - After a refused folder delete, the chat remembers the folder until the user writes again. Deleting its files one by one, moving it away or running a script that does so is refused without a second question. It does not cover Windows paths, programs that build the path themselves, links, or writing over a file, and a restart forgets it.
   - Outbound HTTP fetches validate resolved DNS addresses through `is_blocked_ip` to block loopback, private, link-local, and metadata SSRF targets.
   - `apply_unified_diff` rejects path traversal (`..`), absolute paths, and symlinks whose canonicalized target escapes `repo_dir`, taking backups before writes and restoring on error.
   - `~/.modesty/audit.db` enforces `BEFORE UPDATE` and `BEFORE DELETE` SQLite triggers and a SHA-256 hash chain (`v2`) so audit records remain tamper-evident and append-only.

5. **Compartmented Workspace Scopes (`crates/modesty-core/src/scopes.rs`):**
   - Vaulted and client-isolated scopes enforce `no_rsi_export`, `local_only`, egress isolation, and firm-locked configuration merging so restricted client data cannot leak into training exports or external providers.

6. **End-to-End Encrypted Peer Messaging and Relay (`modesty-peer`, `modesty-relay`):**
   - Peer sessions use P-256 identity keys, ephemeral ECDH key exchange, and `XChaCha20-Poly1305` authenticated envelopes.
   - `modesty-relay` acts as a zero-knowledge transport and store-and-forward relay without access to plaintext message payloads.

7. **Cryptographically Signed Software Updates:**
   - Update manifests (`UpdatesManifest`) use `p256` ECDSA signatures verified against pinned release verifying keys (`ecdsa-p256-sha256`), paired with SHA-256 artifact digests before installing desktop or gateway updates.

8. **Gateway Token (`gateway_auth`):**
   - The public host and hosted gateways always ask for the token in `<data_dir>/gateway_token`. `gateway_auth` in `config.toml` decides for everyone else: this machine, the LAN, and the tailnet.
   - `warn` (default) serves callers without a token and logs each one, at most hourly. `on` refuses them. `off` serves them silently. `MODESTY_GATEWAY_AUTH` overrides the setting. With a firm config, the stricter of the two settings counts.
   - On Linux, programs that run as the gateway's own account need no token. On Windows and macOS the gateway cannot see which account is calling, so there `on` refuses every caller without a token.
   - Where a token is required, `/api/health` still answers without one, but only says that the gateway is alive.

## Supported Versions

| Version | Supported |
| --- | --- |
| `main` (`0.1.x`) | Yes |

## Reporting a Vulnerability

If you discover a security vulnerability (such as secret leakage, policy or scope bypass, SSRF, path traversal, WebView sandbox escape, signature bypass, or authentication bypass):

1. **Do NOT open a public GitHub issue, discussion, or pull request.**
2. Email **security@onyxisystems.com** (or follow the disclosure instructions at **https://onyxisystems.com/security**), or use GitHub Private Vulnerability Reporting on the repository if available to you.
3. Include a clear description, affected crate or file, reproduction steps or a minimal proof of concept, and any suggested mitigation.

## Commercial Disclosure SLAs

Onyx Intelligence Systems LLC operates the following coordinated vulnerability disclosure schedule:

- **Initial acknowledgement:** within 48 hours of receipt.
- **Severity triage and validation:** within 7 calendar days of receipt.
- **Remediation and coordinated disclosure:** target resolution within 90 calendar days (faster for critical active-exploitation findings), with optional researcher credit upon mutual consent after a fix is released.
