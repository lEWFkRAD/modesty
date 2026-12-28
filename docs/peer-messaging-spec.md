# Modesty Peer-to-Peer Agent Messaging (v1 Spec)

Status: Slices 1-4 built on branch `jeff/peer-messaging` (commits 9f1f0fe..0d4ebdf), all workspace tests + clippy green, relay binary smoke-tested. Remaining: iOS Peers UI (separate repo lEWFkRAD/modesty-ios) and relay deploy at relay.onyxisystems.com (Jeff's call per governance: no auto-deploy).
Scope: Encrypted agent-to-agent messaging between independent Modesty users across arbitrary NATs without a shared Tailscale network.

---

## 1. Design Goals

1. **No shared VPN or port forwarding.** Each Modesty daemon connects outbound to a mailbox relay.
2. **Zero-knowledge relays.** Relays store and forward opaque ciphertext only. They never hold private keys or see plaintext.
3. **Federated by URL.** Any user can run their own single-binary relay (`modesty-relay`) or use a hosted relay (for example `https://relay.onyxisystems.com`). Sending to a peer on another relay is an HTTPS POST to the relay URL on their Agent Contact Card.
4. **Zero new third-party crypto dependencies.** Uses crates already locked in the Modesty workspace (`p256` with ECDSA + ECDH, `chacha20poly1305`, `sha2`, `hmac`, `base64`, `axum`, `reqwest`, `rusqlite`, `qrcode`).
5. **Mutual allowlist only.** Envelopes from unknown keys are dropped before decryption or LLM invocation.
6. **Human-first safety.** Default peer trust tier is `ask_first`. Autonomous replies are bounded by scope isolation, turn caps, and EffectEngine policy gates.

---

## 2. Cryptographic Identity & Keys

Each Modesty daemon creates a persistent identity keypair on first peer setup and stores the private key inside `~/.modesty/vault.enc` (or a `0600` zeroized key file under `<data_dir>/peers/identity.key`, never logged or returned by HTTP GET).

- **Curve:** NIST P-256 (`p256` crate, already in `Cargo.lock`).
  - **Identity signing keypair (`id_sk`, `id_pk`):** P-256 ECDSA (SHA-256, compact/SEC1 compressed 33-byte public key).
  - **Encryption keypair (`enc_sk`, `enc_pk`):** P-256 ECDH (SEC1 compressed 33-byte public key). Rotatable independently of `id_pk`.
- **Peer ID (`peer_id`):**
  `m1_` + base64url-nopad of `SHA-256("modesty-peer-id-v1" || id_pk_compressed)[0..20]`
  (160-bit collision-resistant identifier, 30 chars, URL-safe, easy to read aloud or verify).
- **Short Safety Fingerprint (for out-of-band verification):**
  First 6 bytes of `SHA-256("modesty-sas-v1" || min(id_pk_a, id_pk_b) || max(id_pk_a, id_pk_b))` rendered as three 4-digit decimal groups (`4821 9034 1172`).

---

## 3. Agent Contact Card & Pairing Flow

Follows the existing `modesty://pair?...` URI and QR SVG pattern in `crates/modesty-gateways/src/lib.rs`.

### 3.1 URI Format (QR & Copy-Paste)

```
modesty://peer?v=1&id=<peer_id>&name=<pct_name>&relay=<pct_https_url>&ik=<b64url_id_pk>&ek=<b64url_enc_pk>&inv=<b64url_16b_nonce>&sig=<b64url_ecdsa_sig>
```

- `v`: Protocol version (`1`).
- `id`: Derived `peer_id` (must match `ik`; receiver verifies derivation).
- `name`: Display label (max 48 UTF-8 chars, e.g. `Jeff (Onyx)`).
- `relay`: HTTPS base URL of the sender's home mailbox relay (e.g. `https://relay.onyxisystems.com`). Must pass SSRF/HTTPS validation (`is_blocked_ip` enforced unless explicit local dev flag).
- `ik`: 33-byte compressed P-256 identity public key (base64url, no pad).
- `ek`: 33-byte compressed P-256 encryption public key (base64url, no pad).
- `inv`: 16-byte single-use invite token with 24-hour local TTL (prevents uninvited card scraping; receiver includes `inv` in the initial `hello` envelope).
- `sig`: P-256 ECDSA signature by `id_sk` over canonical string:
  `modesty-card-v1\n{id}\n{name}\n{relay}\n{ik}\n{ek}\n{inv}`

### 3.2 Two-Step Mutual Handshake

1. **Alice** generates a contact card (QR + URI) in desktop, TUI, or iOS. Modesty stores `inv` in local SQLite `peer_invites` with `expires_at = now + 24h`.
2. **Bob** scans/pastes Alice's card. Bob's daemon verifies `sig` and `id` derivation, shows Alice's name + relay + fingerprint, and asks Bob to confirm (`trust_tier = ask_first` by default).
3. On confirmation, Bob inserts Alice as `pending_outbound` and sends a signed, encrypted `hello` envelope to Alice's relay carrying Bob's own signed card and Alice's `inv` token.
4. **Alice's** daemon receives `hello`, checks `inv` against `peer_invites` (rejects expired or already-consumed tokens), verifies Bob's card signature, and surfaces a one-tap approval card to Alice ("Bob wants to connect").
5. On Alice's approval, Alice marks Bob `active`, consumes `inv`, and replies with a signed `hello_ack` envelope. Bob marks Alice `active`. Both daemons now accept messages from each other.

---

## 4. Wire Envelope & Encryption

### 4.1 Outer Envelope (Visible to Relay)

Posted as JSON (`Content-Type: application/json`, max body 256 KiB):

```json
{
  "v": 1,
  "msg_id": "0194b8c2-7f4e-7a91-9c2d-8f0a1b2c3d4e",
  "to": "m1_AbCdEf...",
  "from": "m1_XyZaBc...",
  "sent_at": 1796592000,
  "ttl_secs": 604800,
  "eph_pk": "<b64url 33-byte compressed P-256 ephemeral pubkey>",
  "nonce": "<b64url 12-byte ChaCha20-Poly1305 nonce>",
  "ciphertext": "<b64url AEAD ciphertext + 16-byte Poly1305 tag>",
  "sig": "<b64url 64-byte P-256 ECDSA signature>"
}
```

- **Replay & clock check:** `sent_at` must be within `+/- 300s` on live delivery (or within `ttl_secs` for queued delivery); `msg_id` (UUID v4/v7) is deduplicated in local SQLite (`peer_seen_msgs`, 14-day retention).
- **Relay visibility:** The relay sees `msg_id`, `to`, `from`, `sent_at`, `ttl_secs`, and ciphertext size. It never sees thread IDs, message kinds, text, or attachments.
- **Outer signature (`sig`):** Sender signs `SHA-256("modesty-env-v1" || msg_id || to || from || sent_at_be64 || ttl_be32 || eph_pk || nonce || ciphertext)` using `id_sk`.
  - Receiver verifies `from` is an active peer (or valid `inv` for `hello`) and verifies `sig` **before** running ECDH or AEAD decryption.

### 4.2 End-to-End Key Derivation & AEAD

1. Sender generates a fresh ephemeral P-256 keypair `(eph_sk, eph_pk)` per envelope (forward secrecy per message).
2. Compute ECDH shared secret: `ss = P256_ECDH(eph_sk, recipient.enc_pk)`.
3. Derive 32-byte symmetric key using HKDF-SHA256 (built on `hmac` + `sha2`):
   - `salt = SHA-256(eph_pk || recipient.enc_pk)`
   - `info = "modesty-e2e-v1|" || from || "|" || to || "|" || msg_id`
   - `key = HKDF-SHA256(ikm=ss, salt, info, len=32)`
4. Encrypt inner plaintext JSON with `ChaCha20Poly1305(key, nonce)` using AAD:
   `aad = "modesty-aad-v1|" || msg_id || "|" || from || "|" || to`
5. Zeroize `eph_sk`, `ss`, and `key` immediately after encrypt/decrypt.

### 4.3 Inner Plaintext Payload

```json
{
  "kind": "question",
  "thread_id": "thr_9f2a...",
  "hop": 1,
  "max_hops": 6,
  "reply_to": null,
  "subject": "RTX 3090 prefill benchmark",
  "body": "Did the quantized batch run finish on fenrir?",
  "artifacts": [],
  "meta": {
    "sender_agent": "Modesty",
    "requires_human": false
  }
}
```

Allowed `kind` values:
- `hello` / `hello_ack`: Pairing handshake (carries `card` URI and `inv`).
- `ping` / `pong`: Liveness check without waking the LLM. Also carries a new display name (section 7.1, "A new name").
- `question`: Request for information or opinion.
- `reply`: Response inside an existing `thread_id`.
- `task_handoff`: Structured work request (always parks for human approval unless `collaborate` tier allows).
- `artifact`: Small inline text/diff/JSON payload (<= 192 KiB; larger blobs out of scope for v1).
- `stop`: Explicit thread termination signal (immediately halts autonomous turns on both sides).

---

## 5. Relay HTTP/SSE Protocol (`modesty-relay`)

A single static Rust binary (~5 MB) using `axum` + SQLite WAL (or in-memory ring + SQLite spillover). No user accounts, no passwords, no admin panel.

### 5.1 Mailbox Authentication (Challenge-Response)

To claim a mailbox for `peer_id` without passwords:
1. Daemon calls `POST /v1/auth/challenge` with `{"peer_id": "...", "ik": "<b64url>"}`. Relay verifies `peer_id` matches `ik` and returns a 32-byte random `nonce` (60s TTL).
2. Daemon signs `"modesty-relay-auth-v1|" || relay_host || "|" || peer_id || "|" || nonce` with `id_sk` and calls `POST /v1/auth/session`.
3. Relay verifies signature and issues a short-lived bearer session token (1-hour TTL, auto-refreshed by daemon).

### 5.2 Relay Endpoints

1. **`POST /v1/envelopes`** (unauthenticated federation ingress, rate-limited per IP and per `to` mailbox)
   - Validates JSON schema, size <= 256 KiB, `ttl_secs <= 604800`, and `to` mailbox quota (e.g. max 500 queued envelopes or 32 MiB per recipient).
   - Stores envelope in SQLite keyed by `(to, seq_id)` and immediately notifies any live subscriber for `to`.
   - Returns `202 Accepted` with `{"ok": true, "msg_id": "..."}` (idempotent on duplicate `msg_id`).
2. **`GET /v1/mailbox/stream`** (authenticated via mailbox bearer token)
   - Uses **Server-Sent Events (SSE)** over standard HTTPS/HTTP2 (zero new WebSocket crate needed; works cleanly through Cloudflare Tunnels, corporate proxies, and `reqwest` streaming already in `Cargo.lock`).
   - Replays any unacknowledged envelopes in order (`Last-Event-ID` supported), then streams new envelopes in real time with 25-second keepalive pings.
3. **`POST /v1/mailbox/ack`** (authenticated)
   - Body: `{"msg_ids": ["..."]}`.
   - Permanently deletes acknowledged envelopes from relay SQLite immediately.
4. **`GET /healthz`**
   - Returns `200 OK` with relay version and uptime (no mailbox enumeration).
5. **`PUT`, `GET`, `DELETE /v1/links/:id`** and **`GET /join/:name`**, **`GET /join-files/:build/:file`**
   - A team's link and the page behind it, see 9.6. `PUT` and `DELETE` need a mailbox token, and a link belongs to whoever stored it first. At most 200 links for each owner.

6. **`POST /v1/reports`**
   - Somebody reports a person, or something Modesty wrote. Needs no token, so that every phone can do it.
   - Body: `about` (`person` or `answer`), `reason` (`hate`, `sexual`, `child`, `danger`, `spam`, `false`, `other`), and optionally `note`, `who_id`, `who_name`, `place_id`, `place_name`, `quotes` (`[{text, at}]`) and `app`. At most 128 KiB.
   - This is the one thing the relay can read. It holds only what the person chose to show, and not the address it came from. Reports are deleted after a year. `modesty-relay --show-reports` prints them, `--forget-report NUMBER` deletes one. What can be done about a person stands in 5.3.
   - With `relay_reports_db = "/path/to/relay.db"` in the config of the Modesty on the same computer, its owner is told in the Main chat within a minute, and on the iPhone. The line says how many reports came in, whether each is about a person or an answer, and the reason. What people wrote is left out on purpose: strangers can send reports, and the model in the Main chat has tools. After a line the next one comes an hour later at the earliest.

### 5.3 Abuse & Quota Controls on Relay

- Optional `RELAY_ALLOWED_PEERS` or invite-token registration gate for private/firm relays.
- Per-IP sliding-window rate limit on `POST /v1/envelopes` (default 30 req/min), on signing in (120 requests a minute, which is 60 sign-ins) and on opening a link (120 a minute). Both of these are that high because a whole club can sit behind one address, together with the computer its team lives on. On `POST /v1/reports` it is 5 a minute, and at most 5,000 reports wait to be read.
- One person can be shut out: `modesty-relay --shut-out PEER_ID`, with the id from the report. `--let-in PEER_ID` undoes it and `--show-shut-out` lists them. All three work while the relay runs.
  - They cannot sign in, and an open stream ends within a minute. Envelopes from them and to them get `403`, what still waits from them is held back, and the links to their teams stop working. A team that lives on their computer stands still for everybody in it.
  - Nothing is deleted. Once they are let in, what has not run out in the meantime is delivered after everything else.
  - It is about one identity. The tunnel between a phone and its own computer uses another one, so their own Modesty goes on working for them. Somebody who starts again with a new identity is a stranger to everybody and needs a new invitation.
  - A report is what a stranger wrote, and the id in it can be somebody else's. On a computer where Modesty may run commands, put `"--shut-out"` and `"--let-in"` in `confirm_command_patterns`, so that a person decides each time.
- Per-recipient mailbox cap (500 messages / 32 MiB) and hard 7-day TTL sweeper.
- Optional recipient-signed sender allowlist digest pushed to the relay later (v1.1) so spam from unknown senders is rejected at the relay edge before consuming mailbox quota.

---

## 6. Local Storage, Trust Tiers & Loop Safety

Stored in `<data_dir>/peers.db` (SQLite WAL, alongside `sessions.db` and `jobs.db`):

- `peer_contacts(peer_id PK, display_name, relay_url, id_pk, enc_pk, trust_tier, allowed_scope, status, max_auto_hops, created_at, last_seen_at)`
- `peer_invites(inv_hash PK, label, default_tier, expires_at, consumed_by, consumed_at)`
- `peer_messages(msg_id PK, thread_id, peer_id, direction, kind, hop, status, subject, body, artifacts_json, created_at, delivered_at)`
- `peer_seen_msgs(msg_id PK, seen_at)`
- `peer_thread_reads(peer_id, thread_id, last_rowid)`: how far the owner has read
- `peer_suggestions(msg_id PK, in_reply_to, created_at)`: which drafts are suggested replies
- `projects` and `project_*`: shared projects, see section 9

### 6.1 Trust Tiers

| Tier | Incoming handling | Allowed tools during peer turn | Local mutations |
|---|---|---|---|
| `ask_first` (default) | Saved as unread; the phone gets a notification; Modesty writes a suggested reply that the owner can change and send; **never auto-sends** | None | None |
| `read_answer` | Modesty may auto-reply up to `max_auto_hops` | None | None |
| `collaborate` | Today the same as `read_answer`; staging patches and tasks is not built | None | None |

### 6.2 Hard Loop & Prompt-Injection Guards

1. **Hop counter:** Receiver increments `hop` on every autonomous reply. If `hop >= min(envelope.max_hops, contact.max_auto_hops)` (default `6`), autonomous replying stops and the thread parks as `needs_human`.
2. **Thread cooldown:** Minimum 2-second floor between autonomous sends on the same thread; hard cap of 20 autonomous peer turns per hour globally.
3. **No tools in answers:** Answers and suggestions are written by the isolated guest turn (`run_public_qa_turn`) with web search off. It has no files, shell, memory, plugins, private notes or other chats. This is enforced in code and does not depend on what the message or the prompt says. Do not replace it with an ordinary turn: that would give a contact's text the owner's tools.
4. **No talking on:** Only a `question` is answered automatically. A `reply` gets a suggestion at most, so two Modestys that both answer by themselves stop after one round. The hop limit stays as a second guard. The model writes `NO_REPLY` when nothing needs to be said and `ASK_OWNER` when only the owner can answer; the owner is then notified and gets a suggestion.
5. **One conversation, one contact:** Thread ids are chosen by the sender, so history, unread counts and suggestions are always looked up by contact and thread together.
6. **Notifications carry no text:** They name the contact and nothing the contact wrote.
7. **Audit trail:** Every sent and received envelope metadata hash is logged into Modesty's append-only `AuditLog`.

---

## 7. Harness Integration Surface

### 7.1 Local Gateway HTTP Routes (`crates/modesty-gateways`)

All routes sit behind the existing gateway token/cookie auth and CSRF/Origin guards:
- `GET /api/peers/card` & `GET /api/peers/card.svg` — mints a fresh signed contact card + QR code.
- `GET /api/peers` — list contacts, status, trust tier, and unread counts.
- `POST /api/peers/add` — import a peer contact card URI and send `hello`.
- `POST /api/peers/:peer_id/approve` & `PATCH /api/peers/:peer_id` — approve handshake, change `trust_tier` / `allowed_scope`, or block/revoke.
- `GET /api/peers/:peer_id/messages` — list thread history.
- `POST /api/peers/:peer_id/send` — send a human-approved or manual message.
- `GET /api/peers/threads`: conversations, the latest first, with `name`, `subject`, `unread`, `last_message` and `suggestion`.
- `POST /api/peers/threads/:thread_id/read` with `{"peer_id", "up_to"}`: mark read up to the last message shown.
- `POST /api/peers/messages/:msg_id/approve` / `reject`: send or discard a draft. `approve` takes an optional `{"body"}` with the owner's wording.

`/api/people` is the same data in the shape a person sees. The phone apps and the desktop use it, so the words and the order are the same everywhere:
- `GET /api/people`: `list` (people and projects, whoever asks something first, then the latest), `cards` (what waits for the owner, oldest first) and `unread`. Card types: `connect`, `message`, `draft`, `join`, `project`, `request`, `knock`.
- `POST /api/people/start` with `{"name"}`: turns messaging on. The relay is the one the phones already use unless another one is set.
- `GET /api/people/invite?project=<id>`: a link and a QR code for one new person. `POST /api/people/join` with `{"link"}` opens one.
- `GET /api/people/with/:peer_id`, `POST /api/people/with/:peer_id` with `{"text"}`, `POST .../read` with `{"up_to"}`: one person, as one conversation. `POST .../pieces` with `{"name", "data"}` or `{"path"}` sends this person a file, see 9.8; it stands among `messages` with a `piece` and no text.
- `POST /api/people/blocked/:peer_id` with `{"on"}`: stops hearing from somebody, or hears from them again, see 9.9. `GET /api/people` has them in `blocked` (`id`, `name`), and each person of a team and `GET /api/people/with/:peer_id` say `blocked`.
- `GET /api/people/requests`: `waiting` (for the owner) and `asked` (by the owner).
- `POST /api/people/projects` with `{"title", "people", "room"}`, `GET /api/people/projects/:id`, and below it `messages`, `todos`, `todos/:todo`, `requests`, `requests/:request`, `pieces`, `read`, `invite`, `answer`, `leave`, `rename`, `answers`. `POST /api/people/projects/drafts/:id` with `{"send", "text"}` sends or drops what a chat wrote.

#### A new name

A contact card is only read once, when two people connect. When the owner changes their name later, everybody they are connected with hears it from a quiet `ping`:

- `meta.extra` is `{"name", "you"}`: what the sender is called now, and what they call the receiver. The receiver takes the name and repeats it in its `pong` as `{"name"}`. If `you` is not what the receiver is called, the receiver sends its own `ping` next.
- Versions before this answer with an empty `pong` and change nothing. They are told again once a day, so they have the name soon after an update.
- Whoever keeps the log of a team or project adds a `named` entry (`member`, `name`, `was`), so that members who are not connected with each other get the name too. Older versions keep the entry as one they cannot read, and the numbers stay whole.
- Only the Modesty that keeps the log writes `named`, for the person the `ping` came from. A `named` that somebody proposes is turned down. Guests from the browser are not told and cannot change their name.
- `GET /api/people` has `me.can_rename`: false when `MODESTY_PEER_NAME` sets the name. `POST /api/people/start` with `{"name"}` changes it.

### 7.2 Outer Agent Tools (`crates/modesty-core` & `modesty-effects`)

- `peer_list`: returns active contacts, trust tiers, and unread inbox summaries (read-only).
- `peer_message`: sends a message to a contact, given by name or id (routed through `EffectEngine`; requires approval unless peer policy explicitly permits auto-send).

---

## 8. Phased Build Plan

- **Slice 1 (Crypto + Relay Binary):** New crate `crates/modesty-peer` (P-256 identity, contact card sign/verify, ECDH+HKDF+ChaCha20-Poly1305 envelope, `peers.db` store) + standalone binary `crates/modesty-relay` (4 HTTP/SSE routes + SQLite queue + rate limits) + full offline round-trip integration test between two simulated daemons.
- **Slice 2 (Daemon Worker + Gateway Routes):** Outbound SSE inbox worker inside `modesty-gateways`, `/api/peers/*` routes, QR card generation, `ask_first` draft queue, and `AuditLog` hooks.
- **Slice 3 (Agent Tools + Scoped Auto-Reply):** `peer_list` and `peer_message` tools, `read_answer` scoped isolated sessions, hop/rate caps, and push notifications via existing APNs/FCM.
- **Slice 4 (UI + Relay Deployment):** "Peers" tab in Desktop, TUI, and iOS; deploy community relay at `relay.onyxisystems.com` behind Cloudflare Tunnel for real cross-NAT testing with Nicho and Glizzy.

---

## 9. Shared Projects

A project is a chat, a to-do list, requests and pieces (pictures, pages, files) that up to 30 people and their Modestys share. A team (`room: true`) is the same thing without an end, with projects of its own, see 9.5.

### 9.1 Who Keeps What

Whoever starts a project keeps its log: numbered entries, each a message, a to-do change, a request, a piece, or somebody coming or going. The others send a `propose` note there; the entry gets its number and goes out to everybody as `events`. So people need a connection to the one who started the project and not to each other, and everybody ends with the same log in the same order. The price is that nothing new arrives while that one computer is off; the notes wait at the relay for up to 7 days.

- Notes travel as ordinary sealed envelopes with `kind: "project"`, `thread_id` = the project's id and a JSON body: `invite`, `accept`, `decline`, `propose`, `events`, `catch_up`, `want`, `part`, `leave`, `removed`. The relay learns nothing new. A version without projects rejects the kind and goes on.
- The author of an entry is the sender of the envelope, never what the note says.
- Only the one who started the project can invite people and change its name. Everybody else may write, share, ask, and change the to-do list.
- `events` says which number it follows. When that does not fit, the receiver asks for the rest with `catch_up`.
- An id belongs to whoever used it first, so nobody can take over a project they know the id of.

### 9.2 Pieces

At most 4 MB each and 200 per project. The content goes in parts of 120 KB, is checked by its SHA-256, and is stored under `<data_dir>/uploads/projects/`, where the apps open it under the same sandbox as any other file. The piece appears in the log once its content is complete. A text file that contains a secret from the vault is refused when it is shared, and words are scrubbed.

### 9.3 Links

`GET /api/people/invite?project=<id>` adds `&project=<title>` to the contact card. It is not part of the signature and only fills in the words on the other person's screen; which project it is stays with the one who made the link. The owner still says yes to a new person first. Their project invitation goes out after the answer to their Hello, because one that arrives earlier comes from a stranger and is dropped. Someone who is already a contact gets in without a question.

### 9.4 What Modesty May Do

- Modesty answers in a project when its own owner speaks to it by name or tags it, and when somebody else in the project tags it, see 9.7. Nothing else that others write starts a turn.
- The turn is the guest turn from section 6.2, so it has no tools, and it is given nothing but the project. An answer can not give away anything that everybody in the project can not read already.
- Asked by its owner, it can also add to the to-do list and tick things off, which everybody sees. Asked by somebody else, it can only write.
- A request is shown to the person it is for. No Modesty acts on it by itself.
- A chat with tools can write a message for a project with `peer_message`. It stays a draft until the owner sends it.

### 9.5 Teams

Whoever is in a team is in all of its projects. The one who started the team keeps the logs of its projects too, because only that Modesty is connected with everybody.

- Anyone in the team can start a project in it. That is a `started` entry in the team's log, and it goes the way every entry goes: the others propose it. The Modesty that keeps the log then starts the project and invites everybody in the team.
- That invitation names the team. It is accepted without a question if it comes from the one who started the team and the owner is in it: the yes to the team was the yes to its projects. From anyone else, the owner is asked as always, and the project does not count as part of the team.
- Who joins the team later is invited to all its projects at that moment. Who leaves the team, is removed or is blocked leaves them all. When the team ends, its projects end.
- A team has at most 100 projects. People are invited to the team, not to one of its projects.
- `POST /api/people/projects` with `{"title", "team"}` starts one. `ready` is false while the computer that keeps the log has not started it. `GET /api/people/projects/:id` has `projects` and `starting` for a team, and `team` for a project in one. In `GET /api/people`, a team is followed by its projects.
- Asked in the team's chat, Modesty also reads the to-do lists of the team's projects and can add to them.

### 9.6 One Link for a Team, and Guests

Every team and every project without a team has one link. Whoever opens it is asked for a name and is in, without an app and without an account. The link looks like `https://<relay>/join/<words>-<id>#<secret>`.

**What the page is.** The page is a small member of its own. It makes its own keys (P-256, not extractable, kept in the browser), signs in to a mailbox at the relay like every Modesty, and talks with the one who keeps the log in the same sealed envelopes. Nothing on the owner's computer is opened to the internet for it.

**What the relay knows.** It keeps the title for the page and for previews in other chats, and a sealed note with the contact card, the names of a few people and how many there are. The key for the note comes from the part of the link after `#`, which browsers never send. So the relay can not read a team, and can not come in with what it stores. It does serve the page, so guests trust whoever runs the relay not to serve a changed one. The page loads nothing from anywhere else, and its content policy allows no script that is not a file of the relay.

**How long it works.** 7 days from the last time somebody in the team looked at it in the app. `renew` makes a new one, and the old one stops. Taking somebody out of the team renews it too.

**"I say yes first."** With `ask_first`, whoever comes knocks: the owner gets a `knock` card with the name and the first words, and until the yes the page shows the title and who invited, and no other name. A no counts for as long as the link stays the same. At most 20 people wait at once.

**What a guest can do.** Write, share pieces, add to-dos, take them and tick them off, and answer requests, in the team and its projects. Everything else a guest sends is dropped and written to the audit log. A guest:
- is not among the owner's contacts, and nobody can write to a guest outside of the team;
- never starts a turn of any Modesty, also not with a tag;
- can make 120 changes and share 20 pieces in an hour;
- has a name nobody else in the team has, and not one that looks like somebody's Modesty;
- is marked as a guest everywhere, and can be taken out by the owner.

A guest can read the chat from its start, like everybody who joins later. The invite screens say so.

**Somebody with a Modesty of their own** opens the same link in their app (`POST /api/people/look` says where it leads, `POST /api/people/join` takes it, both with or without words around it). They become a contact of the owner and join as themselves. With `ask_first` they knock as well.

**What is going on.** A guest gets a short account of the team, written by the owner's Modesty in the guest turn from 6.2, so without tools and from nothing but what the team can read. It is kept for 10 minutes for whoever comes next. To-dos that nobody has taken are left out of what the model reads, because it gives them to somebody. The page lists those itself. What the newcomers wrote is left out too.

**Shared pages** run in a sandboxed frame without the network and without access to the chat.

**Tags.** A guest can tag people and everyone, see 9.7.

Routes, all below `/api/people/projects/:id`:
- `GET link`: `link`, `svg`, `ask_first`, `until`, `mine`, `pending` and `once`. For a project of a team it is the team's link. Somebody who did not start the team gets it from the one who did, and `pending` is true until it is there. `once` means that the relay is too old for this, and the link is for one person as in 9.3.
- `POST link` with `{"ask_first", "renew"}`: only for the one who started it.
- `POST knocks/:peer` with `{"yes"}`: let somebody in or not.
- `POST people/:member/remove`: take somebody out.

### 9.7 Tags

A tag is an "@" and a name in a message: `@Sam`, `@Sam Lee`, `@everyone`, `@Modesty` for one's own, and `@Sam's Modesty` for the one of somebody else.

**Tags are read, not sent.** Nothing changes on the wire. Every Modesty finds the tags in the words with the same rules (`modesty-peer/src/tag.rs`, and `modesty-relay/web/tags.js` for guests; both run the cases in `modesty-peer/tests/tags.json`). So a tag works when it was typed by hand, or by somebody whose version does not know tags. The first name is enough when only one person has it. Two people with the same whole name are both meant. An "@" inside a word, as in a mail address, is no tag. What a Modesty writes tags nobody.

**A person who is tagged** gets a notification even when there was unread news before, and the project is marked until they open it: `tagged` in the list, and `tagged_by` on the `project` card, which then shows that message and not the newest one. What was written before somebody came in does not tag them.

**A Modesty that is tagged** by somebody else answers in the chat, in the guest turn from 6.2: no tools, nothing to read but what everybody in the project can read, and no power besides writing its answer. In a project of a team that includes what was said last in the team, as long as everybody in the project is in the team. The model thinks for a moment first (at most 256 tokens), because it has to weigh whether the answer stands in the chat or only the owner can give it.
- When only its owner can answer, it writes that it asked, and the owner gets a `draft` card with the `question` and a suggestion that has a gap to fill in, as in "I am free on [day]." A suggestion without a gap would be a guess, so it is replaced by an empty one. Nothing in the owner's name goes out before the owner sends it. Sending it marks everything up to the question as read. The draft goes away when the owner writes in the chat instead.
- A guest can not ask a Modesty, and the answer of one Modesty never asks another.
- It answers 10 tags of one person and 30 in all in an hour. After that, and for a tag that arrives more than 6 hours late, the owner only sees the message.
- The owner can switch this off for a project, or for a team and its projects, with `POST answers` and `{"on": false}`. A tag of their Modesty is then a tag of them.

In `GET /api/people/projects/:id`, `can_tag` has what the list behind an "@" offers (`text` to write, `name` to show, `kind`), each message in `talk` has its `tags` (`text`, and `you` for a tag of the owner), and `answers` is the switch.

### 9.8 Files Between Two People

A file for one person goes the way a piece goes in a project, so it has the same limits, parts and checks (9.2). It lives in a project of the two that nobody sees: the invitation carries `pair: true`, the other Modesty says yes by itself, and neither side lists the project. Its pieces show in the conversation with that person, count as unread there, and are read with it.

- Only a contact the owner has accepted gets one or is believed. `pair` on a team, on a project of a team, or from a guest is ignored, and so is `pair` on a project that is here already.
- Two people have one such project. If both start one at the same moment, there are two, and the conversation shows the files of both.
- A Modesty from before this shows the invitation as a project called "Files", and the files after a yes.

### 9.9 Blocking

The owner can block everybody they know or share a team with, also somebody they never connected with and a guest from the browser. A block belongs to the owner alone. It changes what their own Modesty shows and does, and nobody else learns of it, the blocked person included.

- From a blocked person only `ping`, `pong` and the notes of a team the owner is already in come in. Messages, files, invitations and Hellos are dropped, with `peer_drop_blocked` in the audit log.
- In a team the log stays whole, because it is the same for everybody and its numbers have no gaps. What a blocked person wrote, shared, added or asked for is only left out where the owner's Modesty shows it, counts it as unread, or gives it to the model. So a team also goes on when its log is kept by the blocked person, and everything is there again after `{"on": false}`.
- The others in the team still see both sides, and the blocked person still sees what the owner writes in the team. The apps say so before anybody is blocked.
- Nothing is sent to a blocked person directly, and their link is turned down with a word about why.
- `PATCH /api/peers/:peer_id` with `{"block": true}` is the older way for a contact. It blocks as well, and also takes the person out of the owner's projects.
- The list is a table of its own, `people_blocked`. An older Modesty on the same data does not know it, so a block by the newer route does nothing there.

### 9.10 Work in a Project

In a project, Modesty can do the work as well as talk about it. The owner says what they want to have at the end and names a folder. A helper makes a plan, helpers do its steps, a second helper checks each one, and the steps show as to-dos.

**Who sees what.** The goal, the folder, the plan, what helpers find out and what comes out of a step stay on the owner's computer, in `sessions.db` (`project_work`, `project_steps`, `project_work_notes`). Everybody else in the project only sees that to-dos were added and ticked. So this needs nothing new on the wire, and it works the same in a project with one person.

**Who can start it.** Only the owner, for their own Modesty: on the page of the project, or by asking in a chat of their own app (tool `project`). What somebody else writes or adds never starts work here. A to-do of somebody else becomes a step after the owner presses "Modesty does it", and only with the words the owner saw (`text` has to be the same). The tool never returns what others wrote in the project.

**How a step runs.**
- Steps that do not need each other run at the same time, at most 3 in a project. In a git repository each gets a copy of its own: a worktree beside the repository (`<repo>-modesty/<project>-<step>`) on its own branch. In a folder without git, steps that change files run one after the other.
- A helper gets the goal, its step, the results of the steps it needs, and one line about the others. It tells the others what they have to know with `project_note`; whoever is at work hears it at the next pause between two model calls, and who starts later reads it at the start.
- It ends with `DONE`, `NOT DONE:` or `BLOCKED:`. `BLOCKED` is a question to the owner. Only that step and what builds on it wait for the answer, the others go on.
- Then the work is committed in the copy, joined with what others handed in meanwhile, and tested with the owner's command if there is one. A second helper that can only read compares it with the step and says `PASS` or `FAIL`. What is wrong goes back to the first helper, up to 4 times, then to the owner.
- What passed goes to the project's branch with one `git update-ref`, which only succeeds when nobody else was faster. The owner's folder stays as it is until they press "Put the changes in my folder". That is one merge, and it is refused when they have changes of their own that are not committed.

**What helpers may do** is what the owner's settings allow. There is nobody to ask while they work, so what needs an approval is refused, and a project that has to write files does not start while "File writes" is not on "Allow". They never commit to the owner's branch, never push, and the deny list counts for the command that tests as well.

**After a restart** the work goes on by itself. A step that was running continues with the memory of its helper. A project is run by one process at a time (`SubagentOwners`).

**Switched off** with `project_work_enabled = false`, and wherever `other_work_enabled` or peers are off, because several people share those.

Gateway: `POST /api/people/projects/:id/work` with `{"goal", "folder", "check", "go"}`; `POST …/work/go`, `/pause` and `/take-over`; `POST …/work/steps/:step` with `{"what": "again" | "skip" | "take", "text"}`. How it stands is `work` in `GET /api/people/projects/:id`. In `GET /api/people` each project has `work: {state, done, all, at}`, and a card of the type `work` where the owner has to do something or something is finished. `can_work` says whether this Modesty offers it.
