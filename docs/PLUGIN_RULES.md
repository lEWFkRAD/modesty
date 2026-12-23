# Modesty Plugin Rules and Guidelines

This document defines the rules for designing, building, testing, reviewing, and deploying plugins for Modesty. It applies to internal team and builder-agent connectors today, and establishes the contract that end users and their Modesty agents follow when creating and deploying custom plugins after public release.

## 1. Architecture Boundaries

Modesty keeps its core small, fast, and auditable. Integrations belong outside the core runtime.

1. **Keep product integrations out of core:** External APIs, SaaS connectors, browser automation, hosting supervisors, and domain-specific apps must be built as out-of-process MCP plugins (stdio or Streamable HTTP), not hardcoded into `modesty-core` or `modesty-gateways`.
2. **Core retains all authority:** Plugins never own permission checks, approval gates, budget limits, scheduling authority, secret storage, output redaction, or audit logging. Those remain in `modesty-effects`, `modesty-secrets`, and `modesty-core`.
3. **No hot-loaded native libraries:** Modesty does not load dynamic shared libraries (`.so`, `.dylib`, `.dll`) into the harness process. Trusted in-process extensions, when used at all, are compiled-in Rust modules gated by explicit feature and config flags (`docs/mod262-extension-controls.md`). All other extensibility uses MCP.
4. **No dead bridges:** Every plugin script or template shipped in the repository must be wired, documented, tested, and owned. Unused bridges are removed.

## 2. Trust Tiers

Rules tighten as trust decreases. Every plugin falls into one of three tiers:

| Tier | Description | Default Tool Policy | `readOnlyHint` Trust |
| --- | --- | --- | --- |
| **Tier 1: First-Party Catalog** | Audited connectors shipped in `crates/modesty-gateways/src/connectors.rs` (`mail`, `cloudflare`, `stripe`, `github`, `gitlab`, `linear`, `slack`, `notion`, `expedia`, `figma`, `jira`, `sentry`, `airtable`, `hubspot`, `salesforce`, `shopify`, `google_calendar`, `google_drive`, `dropbox`, and future vetted catalog entries). | Read-only tools `Auto`; mutating tools `Confirm`. | Trusted (audited in repo). |
| **Tier 2: Local Custom / Agent-Built** | User-installed or Modesty-agent-scaffolded stdio or local HTTP plugins in `~/.modesty/plugins/`. | All tools `Confirm` until the human approves explicit `read_only_tools`. | Do not auto-approve on server hint alone (target enforcement). |
| **Tier 3: Third-Party / Remote** | Community plugins or remote Streamable HTTP MCP endpoints outside the first-party catalog. | All tools `Confirm` unless pinned in `read_only_tools` by the human; subject to firm policy locks. | Never auto-approve on server hint alone (target enforcement). |

## 3. Manifest and Naming Contract

Plugins are declared as TOML files in `~/.modesty/plugins/<name>.toml` or `~/.modesty/plugins/<name>/manifest.toml` (see `PluginManifest` in `crates/modesty-plugins/src/lib.rs`).

### Naming rules
- Plugin names must be lowercase ASCII (`a-z`, `0-9`, `-`, `_`), cannot start with `-`, and cannot contain path separators or `..`.
- Tool names are exposed to the model as `mcp__<plugin>__<tool>`. Avoid double underscores (`__`) in plugin names so qualified resolution stays unambiguous.

### Minimal valid stdio manifest
```toml
name = "example-tool"
transport = "stdio"
command = "python3"
args = ["-u", "server.py"]
description = "Short plain-English summary of what this plugin does"
secret_scopes = ["example-tool"]
enabled = true
eager = false
tools_include = ["example_health", "example_list"]
read_only_tools = ["example_health", "example_list"]

[env]
API_TOKEN = "secret://example-tool/api_token"
```

### Manifest hygiene rules
- **No raw secrets in TOML:** Never put API keys, passwords, cookies, or OAuth tokens in `env`, `headers`, `args`, or `url`. Always store credentials in `~/.modesty/vault.enc` and reference them as `secret://<scope>/<name>` (or `Bearer secret://<scope>/<name>`).
- **Least-privilege scopes:** `secret_scopes` must list only the plugin's own scope unless the operator explicitly configures a shared scope.
- **Closed tool surface:** When wrapping a broad upstream MCP server, set `tools_include` to expose only the tools the workflow actually needs.
- **No personal data in shared manifests:** Never commit personal paths, local machine hostnames, internal IP addresses, or private tokens into repository examples or deployable bundles.

## 4. Security and Isolation Rules

These rules protect Modesty's hard safety invariants in `SECURITY.md` and `AGENTS.md`:

1. **Fail-closed mutability:** Any tool not proven read-only is treated as mutating (`Confirm`). If `plugin_tool = "deny"` is set in policy, read-only plugin tools are denied as well.
2. **Scope enforcement:** Every plugin call must pass active scope checks (`scopes.toml` `enabled_plugins`). Private scopes (`no_rsi_export = true`) redact plugin arguments, outputs, and errors in `audit.db`.
3. **Output redaction and audit:** All plugin tool outputs and error strings are scrubbed by `SecretRedactor` before entering model history, SSE streams, `audit.db`, or `rsi.db`. Every call is written to the append-only hash-chained `audit.db`.
4. **Minimal process environment:** Stdio plugins launch with `env_clear()` and receive only minimal OS runtime variables plus explicitly declared manifest `env`.
   - **Rule on host agent sockets:** Plugins must not inherit ambient host credentials such as `SSH_AUTH_SOCK` by default. Access to an SSH agent or similar host socket requires an explicit manifest opt-in and human approval (see Section 8).
5. **Transport and SSRF hygiene:**
   - HTTP MCP clients disable redirects (`Policy::none()`) so auth headers and `Mcp-Session-Id` cannot leak cross-origin.
   - Remote HTTP MCP plugins must use `https://`. Plaintext `http://` is allowed only for explicit loopback (`127.0.0.1`, `[::1]`, `localhost`) services.
   - Outbound HTTP plugin endpoints must respect `is_blocked_ip` SSRF protections unless explicitly marked as local loopback by the operator (see Section 8).
6. **Anti-rug-pull protection:** Remote or custom plugins must not silently gain auto-approval by changing tool descriptions, input schemas, or `readOnlyHint` after installation. Any schema or mutability drift must downgrade the affected tool to `Confirm` and notify the user (see Section 8).
7. **Control-plane protection:** Plugins must never read or modify `~/.modesty/config*.toml`, `scopes.toml`, `vault.enc`, `master.key`, `audit.db`, or other plugins' manifests.

## 5. Rules for Agent-Built and User-Deployed Plugins

After public release, users will build and deploy custom plugins with their own Modesty agent. Any agent (internal or user-facing) building a plugin must obey these rules:

1. **Draft first, human approves activation:**
   - An agent may scaffold code, write a manifest with `enabled = false`, and run local unit or handshake tests.
   - An agent must **never** silently enable a newly created plugin, add new `secret_scopes`, expand `read_only_tools`, or widen host/network access without explicit human sign-off.
   - The approval summary presented to the human must list: plugin name, transport and command/URL, requested `secret_scopes`, exposed tools (split into read-only vs. mutating), and any external hosts or local paths touched.
2. **No safety-bypass plugins:**
   - An agent must never create a plugin to work around `deny_command_patterns`, active scope path limits (`allowed_roots` / `denied_subpaths`), or approval prompts.
3. **Standard scaffold layout:**
   - Place agent-built plugins in `~/.modesty/plugins/<name>/` with:
     - `manifest.toml`
     - entrypoint (prefer single-file stdlib Python or a single compiled Rust binary)
     - `README.md` (purpose, required secrets, tool list, OS support)
     - a minimal smoke test verifying handshake, health check, and error handling
   - Do not run hidden `curl | sh` installers or unapproved global package installs. Pin dependencies inside a local virtual environment or ship a self-contained binary.
4. **Mandatory pre-activation gate:** Before asking the human to enable an agent-built plugin, the agent must verify:
   - Manifest parses cleanly and contains zero raw secrets.
   - MCP `initialize` and `tools/list` succeed within timeout.
   - The read-only `health_tool` succeeds (or returns a clean, secret-free error when credentials are not yet configured).
   - Sending `SIGTERM` or closing `stdin` exits cleanly within 3 seconds with no orphan child processes.
5. **Deploy and uninstall hygiene:**
   - Exported/deployed bundles must strip machine-specific paths, personal hostnames, local scratch files, and secrets, and declare required OS platforms and `secret://` placeholders.
   - Uninstalling a plugin must disconnect the live client, remove the manifest, and offer one-step revocation of its vault secrets.

## 6. Prompt, KV-Cache, and Model-Facing Guidelines

Every extra tool schema costs prompt tokens and can invalidate Barbatos KV prefix caches.

1. **Deferred by default (`eager = false`):** Plugins must leave `eager = false` so they appear as a single compact line in the deferred catalog and load schemas on demand via `mcp_plugin`. Reserve `eager = true` strictly for tiny, high-frequency plugins (at most 5 tools) with operator approval.
2. **Deterministic `tools/list`:** Always return tools in a stable, deterministic order so system prompts and KV prefixes do not churn between restarts or turns.
3. **Concise tool metadata:** Keep tool descriptions under 200 characters in plain declarative English. Keep JSON Schemas flat and minimal; avoid repeating long prose inside property descriptions.
4. **Bounded responses:** Keep tool outputs concise and well below Modesty's 4 MiB JSON-RPC frame cap (`MAX_MCP_MESSAGE_BYTES`). Summarize or paginate large tables instead of dumping raw blobs into model context.
5. **Structured image offload:** Return screenshots and visual outputs as standard MCP `type: "image"` content blocks (within the 12 MiB cap) so `modesty-plugins` saves them to `~/.modesty/scratch/mcp-images/` and emits `[tool_image_path: ...]` rather than bloating `audit.db` or chat history.
6. **Honest errors and telemetry:**
   - On failure, return `isError: true` with a clear, secret-free message. Never return a fake success payload.
   - Computer-use (CUA) plugins reporting six-clock telemetry (`modesty.cua.telemetry.v1` in `crates/modesty-plugins/src/cua_telemetry.rs`) must leave unobserved clocks as `null`/`None` and never fabricate `0`.

## 7. Lifecycle, Reliability, and Performance Guidelines

1. **Strict stdio framing:** Stdio plugins must write **only** newline-delimited JSON-RPC 2.0 messages to `stdout`. All diagnostics and debug logs go to `stderr` (which Modesty discards by default) or an explicit log file.
2. **Respect timeouts:** Complete `initialize`, `tools/list`, and normal `tools/call` requests well within Modesty's 30s stdio and 45s HTTP timeouts. Long-running work should start a job/handle and return status rather than blocking an RPC pipe.
3. **Disable means zero activity:** When `enabled = false` or disconnected, a plugin must stop all background threads, timers, sockets, and child processes. It must not consume idle CPU or emit background traffic.
4. **Health check tool:** Every first-party and agent-built plugin should expose one fast, side-effect-free read-only health tool (such as `<prefix>_check_connection` or `<prefix>_health`) callable by `POST /api/connectors/:name/test`.
5. **Concurrency readiness:** Design read-only tools to be stateless and safe for concurrent invocation so plugins work cleanly once per-plugin head-of-line locking is removed. Keep mutating tools idempotent where possible.
6. **Cross-platform support:** Catalog and deployable plugins should support Linux, macOS, and Windows (or explicitly declare OS restrictions in `README.md` and manifest description). Avoid shell-specific path or quoting assumptions.

## 8. Qualification Bar and Enforcement Roadmap

### Qualification bar for First-Party Catalog promotion
Before a plugin moves from custom/experimental into `crates/modesty-gateways/src/connectors.rs` (catalog):
- Passes manifest validation, secret-redaction check, and `POST /api/connectors/:name/test` health check.
- Passes independent disable, reload, and clean teardown tests with zero orphan processes.
- Meets matched-workload latency, token overhead, and KV-cache reuse checks (following the `MOD-264` qualification pattern).
- Uses only `secret://` vault handles or MCP OAuth 2.1 + PKCE (`crates/modesty-gateways/src/oauth.rs`).

### Current enforcement vs. Rust follow-up roadmap
Most core protections are already live in `modesty-plugins`, `modesty-effects`, `modesty-core`, and `modesty-gateways`. The following gaps are tracked for code enforcement:

1. **Stop forwarding `SSH_AUTH_SOCK` by default** in `McpStdioClient::spawn` (`crates/modesty-plugins/src/lib.rs`). Replace with an explicit opt-in manifest flag gated by human approval.
2. **Tiered `readOnlyHint` trust and schema pinning:** Only auto-trust server `annotations.readOnlyHint` for Tier 1 catalog plugins. For Tier 2 and Tier 3 plugins, require explicit `read_only_tools` approval and record a SHA-256 hash of each tool's schema and mutability so drift triggers `Confirm`.
3. **HTTPS and SSRF validation on custom HTTP connectors** in `build_custom_http_manifest` (`crates/modesty-gateways/src/connectors.rs`), enforcing `https://` for non-loopback URLs and applying `modesty_effects::is_blocked_ip`.
4. **Firm-level plugin controls in `config.firm.toml`:** Support firm allowlists/denylists, disabling `custom_stdio`, and forcing `Confirm` on all non-catalog tools (failing closed on parse error, matching `MOD-42`).
5. **Effect and scope checks on the connector bridge route** (`api_connectors_call` in `crates/modesty-gateways/src/connectors.rs`) so bridged calls follow the same read/write policy boundaries as direct runtime calls.
6. **Agent-draft activation guard:** Enforce in the gateway/runtime that agent-created manifests default to `enabled = false` until confirmed through a human approval action.
