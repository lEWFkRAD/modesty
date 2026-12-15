# Paperclip issue draft — house style (MOD board)

**Not posted.** Per MODESTY POLICY §1 this stays local until Nicho says post. Target: `POST /api/issues` on the MOD board (company `e74e35a3-cb84-47b6-ab3f-d78e7c390b15`, project `db84329d-1ce5-4e5b-81a6-f36eb565a63b`).

All file:line anchors verified against the exact build under test: local clone `/home/guest/work/modesty-main` @ `80f86f7`.

---

**Title:** Modesty stress battery v1+v2 (peer-host): 5 confirmed bugs — empty-200 root-caused to shared session key; max_tokens unenforced

**Description:**

Target repo: modesty (gateway + OAI bridge)
Repo: modesty — https://git.onyxisystems.com/modesty/modesty

Consolidated stress-battery record, drafted by Hermes (blackwell) for Nicho's review — not posted per MODESTY POLICY §1. v1 = 2026-12-14 peer-host (5580 s, 12 logged anomalies); v2 = 2026-12-15 peer-host, build 80f86f7 (gitea/main, binary sha256 4d84caef…). Full report + raw data: ~/work/modesty-stress-collage/DRAFT-CONSOLIDATED-REPORT-20261215.md (935 sysmon + 57 perf samples merged, v1 rows tagged "run":"v1"). Facts are from those files; every claim re-verified against raw data 2026-12-15.

Confirmed bugs, most serious first:

1. EMPTY 200 under concurrency (F-02/N-01). Root cause: `acquire_session_turn` signals cancel BEFORE taking the turn lock — crates/modesty-core/src/runtime/mod.rs:1148 (`signal_cancel`) vs :1149 (`lock_owned().await`); header-less bridge requests all share the "openai-default" session key — crates/modesty-gateways/src/routes/artifacts.rs:937. Deterministic: exactly 1 empty per burst, 12/12 trials. Fix direction verified (unique x-modesty-session-id → 0 empties, 3/3 trials); fix NOT implemented yet. Impact: does NOT block single-turn use; any OpenAI-compatible client that sends no session header (curl, most SDKs) gets a deterministic empty 200 on concurrent requests.
2. max_tokens not enforced end-to-end (F-09). The OAI request struct has no max_tokens field at all — crates/modesty-gateways/src/routes/artifacts.rs:715-719 — so the caller's cap is silently dropped and the runtime's configured cap applies (crates/modesty-core/src/config.rs:168-169). Evidence: 512 cap → 838 tokens (v1); 10 → 190, 64 → 149 (v2, effort=high). Impact: callers can't rely on max_tokens for length/cost control via the bridge.
3. model field silently ignored (N-03). The bridge echoes the requested model back but never routes on it — crates/modesty-gateways/src/routes/artifacts.rs:1048-1056 (echo only; see the never-mutate comment at :1020-1022). Unknown model → 200 with default-model reply (the old bad-model-500 morphed). Impact: clients think they picked a model; they got the default.
4. health stuck "degraded" without a memory service on device (F-01). Status logic: basalt reachable + hindsight unhealthy → "degraded" — crates/modesty-gateways/src/web.rs:905-911. All 935 sysmon samples degraded on peer-host. Impact: cosmetic/observational; gateway fully functional, light never goes green on memory-less devices.
5. data lives in -wal side files; bare `modesty checkpoint` = usage exit 2 (F-08). The Checkpoint command requires a subcommand (list/restore) — crates/modesty-cli/src/main.rs:283-286, :519-529. Impact: data is safe (valid SQLite WAL), but the obvious bare invocation fails; users need `checkpoint list <session>`.

Still open: stream:true → 200 with 0 SSE events on short answers (F-03). Unverified: N-06 build_in_sync=false on a matching sha (web.rs:898-900 compares the runtime-read git rev against the build-time sha; needs device-side check), v1 effort label.

Cross-refs: MOD-47 (evidence format), MOD-12 (verification record), MOD-37 (same empty-completion symptom family, harness-side). Nothing posted to tracker; local draft per MODESTY POLICY §1.