# Connectors

First-party connectors are zero-dependency Python MCP stdio servers in
`scripts/connectors/`, registered as catalog templates in
`crates/modesty-gateways/src/connectors.rs` (`catalog_templates()`), and
tested by `scripts/connectors/test_connectors.py`. Rules live in
`docs/PLUGIN_RULES.md`; the OAuth 2.1 + PKCE flow lives in
`crates/modesty-gateways/src/oauth.rs`.

## Shipped (19)

| id | Script | Auth | Health tool |
|---|---|---|---|
| `mail` | `mail_mcp.py` | IMAP/SMTP app password (Gmail / iCloud / Outlook presets) | `mail_check_connection` |
| `cloudflare` | `cloudflare_mcp.py` | API token or OAuth (`mcp.cloudflare.com`) | `cf_verify_token` |
| `stripe` | `stripe_mcp.py` | API key (`sk_...`) or OAuth (`mcp.stripe.com`) | `stripe_get_balance` |
| `github` | `github_mcp.py` | Personal access token | `gh_whoami` |
| `gitlab` | `gitlab_mcp.py` | Personal access token (`PRIVATE-TOKEN`) | `gl_whoami` |
| `linear` | `linear_mcp.py` | API key or OAuth (`mcp.linear.app`) | `linear_whoami` |
| `slack` | `slack_mcp.py` | Bot token (`xoxb-...`) | `slack_auth_test` |
| `notion` | `notion_mcp.py` | Internal integration secret or OAuth (`mcp.notion.com`) | `notion_whoami` |
| `expedia` | `expedia_mcp.py` | Partner/gateway API key (`EXPEDIA_API_KEY`) | `expedia_whoami` |
| `figma` | `figma_mcp.py` | Personal access token (`X-Figma-Token`) | `figma_whoami` |
| `jira` | `jira_mcp.py` | Cloud email + API token (Basic auth) | `jira_whoami` |
| `sentry` | `sentry_mcp.py` | Auth token (`Bearer`) | `sentry_whoami` |
| `airtable` | `airtable_mcp.py` | Personal access token (`Bearer`) | `airtable_whoami` |
| `hubspot` | `hubspot_mcp.py` | Private app access token (`Bearer`) | `hubspot_whoami` |
| `salesforce` | `salesforce_mcp.py` | Instance URL + OAuth access token (`Bearer`) | `salesforce_whoami` |
| `shopify` | `shopify_mcp.py` | Store domain + Admin API access token | `shopify_whoami` |
| `google_calendar` | `google_calendar_mcp.py` | Google OAuth access token (`Bearer`) | `google_calendar_whoami` |
| `google_drive` | `google_drive_mcp.py` | Google OAuth access token (`Bearer`) | `google_drive_whoami` |
| `dropbox` | `dropbox_mcp.py` | Dropbox OAuth access token (`Bearer`) | `dropbox_whoami` |

## Discussed, not yet built

Named in conversation history, not yet catalog entries:

- **Gmail / Outlook / iCloud (native OAuth)**: covered today by the generic `mail`
  connector's presets (IMAP/SMTP app passwords). A native Google/Graph OAuth variant is still open.
- **iCloud Photos**: no connector yet. Needs a decision on iCloud Drive vs. Photos library access (no simple public API).
- **Discord / Telegram / Twilio**: already wired as gateways (`crates/modesty-gateways/src/telegram/`, SMS webhook), not MCP connectors. Promote to catalog only if agent tool calls are wanted.

## Personal data (Mac mini)

`scripts/personal_data_mcp.py` is not a catalog connector: it is a local
plugin (`~/.modesty/plugins/personal-data.toml`) that reads the operator's
Apple data from their Mac over key-auth SSH. It needs no Apple password,
only Full Disk Access for `sshd-keygen-wrapper` on the Mac.

| Tool | Reads |
|---|---|
| `imessage_recent`, `imessage_search`, `imessage_chats` | Messages history, with contact names added |
| `contacts_search` | Contacts (name, company, phone, email) |
| `calendar_events` | Apple Calendar, repeating events expanded |
| `reminders_list` | Apple Reminders |
| `photos_recent`, `photo_fetch`, `files_search`, `file_fetch` | Photos and files |

`imessage_send` sends one iMessage to one phone number or email. It is off
unless both of these are done, in this order:

1. List it in `config.toml` so every message is approved first, whatever
   `auto_approve` says:
   ```toml
   [policy]
   confirm_plugin_tools = ["mcp__personal-data__imessage_send"]
   ```
2. In the plugin manifest, add `imessage_send` to `tools_include` and set
   `MODESTY_PERSONAL_ENABLE_SEND = "1"` under `[env]`.

The harness must be a build that knows `confirm_plugin_tools`; an older build
ignores the key, and step 2 would then send without asking. The first send
also needs a one-time Automation approval on the Mac (the tool's error says
where). The gate covers this tool, not a shell command that reaches the Mac
some other way: `exec_command` has its own setting.

## Adding one

1. Write `scripts/connectors/<id>_mcp.py` on `_mcp_common`
   (`tool_spec`, `http_json_request`, `run_mcp_server`), explicit
   `readOnlyHint` on every tool, health tool first.
2. Add a `ConnectorTemplate` in `connectors.rs` (secret fields sealed in
   `vault.enc` as `secret://<scope>/<key>`).
3. Register it in `test_connectors.py` (`ALL_CONNECTORS` + mocked
   call test) and in the Rust catalog test.
4. Run `cd scripts && python3 -m unittest connectors.test_connectors`
   and `cargo test -p modesty-gateways --lib connectors`.
