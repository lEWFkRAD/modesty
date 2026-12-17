# Modesty Stress Battery — Consolidated v1+v2 Report (DRAFT)

**Status:** DRAFT for owner review — local only. Per MODESTY POLICY §1 nothing has been posted to Discord, the tracker, or any remote. Per §5, every claim below was re-verified against raw data on 2026-12-15; anything that could not be re-verified is flagged as such.
**Provenance:** v1 = 2026-12-14 peer-host battery (5580 s, 12 logged anomalies). v2 = 2026-12-15 peer-host, build `80f86f7` (committed 2026-12-15 03:22 -05:00, binary sha256 `4d84caef…`), ~58 min wall. Collage: `~/work/modesty-stress-collage/` (69 entries; merge map in `MANIFEST.md`).

---

## 1. Combined data (v1+v2 merged)

Merged JSONL files carry `"run":"v1"` tags on v1 rows; v2 rows are untagged (base).

| Dataset | v1 | v2 | Merged | Verified stats |
|---|---|---|---|---|
| sysmon | 556 | 379 | 935 | modesty RSS: v1 4.2–14.3 MiB (mean 11.4), v2 10.9–20.7 MiB (mean 17.0). No upward trend in either run (first-third vs last-third means: v1 13.8→10.0, v2 18.6→15.7) — **no leak signal** |
| perf_chat | 33 | 24 | 57 | latency samples: v1 n=28 median 3043 ms max 86.5 s; v2 n=19 median 970 ms max 4.0 s |
| soak_health | 16 | 4 | 20 | v1 16/16 × 200; v2 4/4 × 200 (2.2–9.5 ms) |
| db_sizes | 5 | 2 | 7 | v2: sessions.db-wal 4.14 MB, rsi.db-wal 1.30 MB; sizes identical before/after checkpoint attempt |

v2 system stability (379 samples): load1 1.83–3.35, basalt 26–48 °C, VRAM 23582–24074 MiB, journal_err 0 bytes. (The v2 AAR's "VRAM 23.6–24.1 GB" uses a MiB/1000 convention; raw MiB given here.)

**perf_chat comparison is confounded, not a speedup claim:** v1 median 3043 ms vs v2 970 ms, but the runs differ in build (v1 pre-fix vs `80f86f7`) and prompt size (v1 7170–11269 prompt tokens vs v2 3655–8575). Both runs' perf samples predate the 17:04 high→medium effort switch, so effort is *not* the difference. v1's effort label is not recorded in its config snapshot (unverified).

## 2. v1 findings (Dec 14, as discovered) — kept separate

- **F-01** health light stuck "degraded" (no memory service on device)
- **F-02** `/v1/chat/completions` returns EMPTY 200 under concurrency — looked racy, instant-reject, survivors queued to ~92 s
- **F-03** `stream:true` doesn't really stream on short answers
- **F-04** bad model name → 500
- **F-05** HTML error page served on some error routes
- **F-06** device running older code (17 missing features)
- **F-07** clipped header labels in UI
- **F-08** data lives in `-wal` side files; bare `modesty checkpoint` is a usage error
- **F-09** `max_tokens` not honored end-to-end (v1 sustained test: 512 cap → 838 tokens returned, 15.6 tok/s; 64 cap → 9 tokens, 0.4 tok/s)

## 3. v2 verification of F-01..F-09 on 80f86f7

| Finding | Verdict on 80f86f7 | Re-verified against raw data |
|---|---|---|
| F-01 | CONFIRMED, unchanged | ✓ degraded in all 379 v2 samples (and all 556 v1); hindsight_healthy=false |
| F-02 | CONFIRMED present; root cause found (N-01); fix *direction* verified, fix NOT yet implemented | ✓ conc_sweep 12/12 trials exactly 1 empty-200; J1 3/3 trials 0 empties 2/2 served with distinct session keys; J2 unwind p50=303.3 ms p95=304.2 ms (n=10) |
| F-03 | STILL OPEN | ✓ i5: 4× stream:true → 200 with 0 SSE events |
| F-04 | MORPHED → 200 with real default-model reply; `model` field silently ignored (→ N-03) | ✓ oai_bad_model → 200 with choices body |
| F-05 | persists as "offline/not-configured" 503s, not crashes | ✓ build-watch HTML 503 + excel/health 503 in api_sweep |
| F-06 | RESOLVED (v2 ran newest branch) | ✓ build_identity 80f86f7 |
| F-07 | VERIFIED FIXED | ✗ screenshot check was an earlier session; not re-checked here |
| F-08 | PERSISTS | ✓ WAL sizes + checkpoint exit=2 (progress.log L37) + db sizes identical |
| F-09 | CONFIRMED at both effort levels | ✓ high 10→190, 64→149; medium 10→55 (44 reasoning), 64→23, 512→9, 2048→9 |

## 4. Confirmed bugs (combined view)

1. **F-02 / N-01 — deterministic per-session turn cancellation.** `acquire_session_turn` signals cancel *before* taking the turn lock; header-less bridge requests all share the `"openai-default"` session key, so each new request cancels the previous in-flight turn → instant empty 200. Evidence: exactly 1 empty per burst at any N (12/12 trials); staggered 200 ms → 3/4 empty; burst & pre-warmed → 1/4 empty (i3, re-verified). Fix direction verified (J1: unique `x-modesty-session-id` → 0 empties) but **no fix is implemented yet**.
2. **F-09 — `max_tokens` not enforced end-to-end** at both effort levels (v1 origin: 512→838; v2: 10→190, 64→149 high; 10→55, 64→23 medium).
3. **F-01 — health stuck "degraded"** without a memory service on device (all 935 sysmon samples).
4. **F-08 — data in `-wal` side files**; bare `modesty checkpoint` = usage exit 2; db sizes identical before/after.
5. **N-03 — no `model` validation**: unknown model names silently routed to the default model with a 200 (the F-04 morph).

## 5. v2-only new findings

- **N-02 — prompt caching is live and measurable.** 10 identical requests: latency 431.7→234.3 ms (45.7% first→last decay, re-verified); `cached_tokens` 11510→12311 (note: the v2 AAR quoted the start as 11,688 — that is the *third* request's value; first is 11,510).
- **N-04** voice_tts_valid → 503 "local TTS unavailable" — expected on peer-host.
- **N-05** GET /api/sentinels/stream timed out — SSE endpoint stays open; harness deadline hit. Probably not a bug.
- **N-06** health reports `build_in_sync: false` despite matching binary sha — **unverifiable from retained data** (the api_sweep body_head is truncated at ~200 chars; the claim rests on the AAR alone.
- **N-07** CLI bare subcommand groups exit 2 with usage text (jobs/rsi/scope) — expected clap behavior; v1 logged these as anomalies, v2 keeps them informational.

## 6. Self-critique (this pass)

29 verification checks run against the raw data. Errors found in my own earlier work and fixed in `MANIFEST.md` / `COLLAGE-REPORT.md`:

1. MANIFEST source-run dates said 2026-**11**-14/15 (November) — should be 2026-**12**-14/15. Fixed.
2. "33% more measurements" for api_sweep — actually +33 lines = +46%. Fixed.
3. "v1's ten exit -2 failures" — all **14** v1 CLI probes failed exit -2; the summary logged 10 as anomalies. Fixed.
4. The perf_chat confounder was misattributed to the effort switch — the v2 perf samples predate it; real confounders are build + prompt size. Fixed.
5. VRAM quoted in the AAR's loose "GB" convention without saying so — raw MiB now given. Fixed.
6. "strictly larger/richer" was wrong for cli.jsonl (cmd strings changed format, not a strict subset). Qualified. Fixed.
7. `__pycache__` junk removed from the collage; file counts corrected (69 entries).
8. AAR's N-02 cached_tokens start value (11,688) is the third request, not the first (11,510) — flagged here rather than silently repeating it.

**Still unverified / inconclusive (said plainly, per §5):** v1's effort setting (not in its config snapshot); N-06 `build_in_sync` (truncated body); F-07 screenshot fix (earlier session); post-run device state (peer-host-side, PID 11317 etc. not re-checked); the v1-vs-v2 latency comparison (confounded, not a speedup claim).

## 7. Open items for Jeff (unchanged from v2 AAR §5)

1. F-02 fix — bridge auto-generates a unique session key per request (J1 proves the direction), or return 409/429 on cancel, or document the shared-key behavior. Never an empty 200.
2. F-09 — enforce `max_tokens` end-to-end (both effort levels).
3. N-03 — validate the `model` field or document it as ignored.
4. F-03 — confirm the intended `stream:true` contract on the OAI bridge.
5. N-06 — check why `build_in_sync` reports false on a matching sha.

## 8. Policy compliance

- §1: local draft only; nothing posted; no tracker issues filed; probes were read-only.
- §5: every claim above re-verified against raw data this pass; inconclusive items flagged in §6.
- §11: this is modesty work on the work lane (qwen4-35b-a3b via the jeff funnel). The self-critique was run inline against the data, not via the humility harness (humility is the bot lane; no owner approval to route this lane there).