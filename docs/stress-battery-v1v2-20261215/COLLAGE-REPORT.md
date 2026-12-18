# Modesty Stress Battery — Consolidated Report (v1 + v2 collage)

**Collage location:** `~/work/modesty-stress-collage/` (see `MANIFEST.md` for file-level merge map)
**Runs:** v1 = 2026-12-14 peer-host (~93 min, 5580s) · v2 = 2026-12-15 peer-host, build `80f86f7` (~58 min)

---

## What v1 contributed (kept after v2)

v1 was the discovery run. Its unique value that v2 did not replace:

- **sysmon baseline, 556 samples** — modesty RSS 4.2–14.3 MiB (mean 11.4), no leak signal. Merged into `sysmon.jsonl` (935 lines total, v1 rows tagged `"run":"v1"`).
- **soak_health 16/16 × 200** over the long soak window (v2's shortened 25-min soak only got 4 ticks). Merged into `soak_health.jsonl` (20 lines).
- **perf_chat 28 valid samples** — median 3043 ms, max 86.5 s (pre-fix build; effort not recorded in the v1 config snapshot, but reasoning tokens are present in responses). Merged into `perf_chat.jsonl` (57 lines).
- **The concurrency sweep that found the empty-200 anomaly** (`v1_conc_sweep_result.log`, `v1_conc_test_result.json`) — the observation v2 later root-caused.
- **SSE timing baseline** (`v1_sse_timing_result.json`): `/api/chat-stream` ttft 5.71s vs `/api/chat` ttft 13.76s.
- **Sustained decode rate** (`v1_sustained_test_result.log`): 15.6 tok/s at 512 max_tokens (838 tokens returned for a 512 cap — the v1 origin of F-09), 0.4 tok/s at 64.
- **Approval + deny-path test logs** (`v1_approval_test_result.log`, `v1_deny_test_result.log`) — v2 re-ran these as `approval_test.jsonl`/`approval_audit.jsonl`, but v1 logs show the original pending→decide flow with audit IDs.
- **`v1_stress_runner.py`** — original battery definition (v2's `stress_runner_v2.py` supersedes it for reruns).

## What v2 superseded (omitted from collage)

v1's `api_sweep.jsonl` (71→104 routes), `fuzz.jsonl` (24→33 cases), `bugs.md` (12→44 lines), `cli.jsonl`, `progress.log`, `binary_identity.jsonl`, `config.toml.snapshot` (identical), journal logs. For api_sweep and fuzz the v1 route/case sets are verified strict subsets of v2's; v2 versions add `build`, `ctype`, `wall_s`, `stdout_head` fields. `cli.jsonl` is not a strict subset by string — v2 switched to absolute-path commands (v1's bare `modesty` probes all failed exit -2, binary not on PATH).

## v1 → v2 verdict on the Dec-14 findings (F-01..F-09)

| Finding | Status on 80f86f7 (v2) |
|---|---|
| F-01 health stuck "degraded" | **CONFIRMED, unchanged** (all 379 samples; hindsight_healthy=false) |
| F-02 empty-200 under concurrency | **ROOT CAUSE FOUND + fix verified.** Not a race: `acquire_session_turn` cancels the in-flight turn before taking the per-session lock; all header-less bridge requests share `"openai-default"`. J1: distinct `x-modesty-session-id` → 0 empties, 2/2 served, 3/3 trials. J2: cancel unwind p50=303.3ms, p95=304.2ms (n=10) |
| F-03 streaming doesn't really stream | **STILL OPEN.** stream:true short prompt → full JSON body; I5's 4 stream requests → 200 with 0 SSE events. Needs Jeff to confirm the bridge contract |
| F-04 bad model → 500 | **MORPHED** → now 200 with real default-model reply; `model` field silently ignored, zero validation (new sub-finding N-03) |
| F-05 HTML error page | build-watch HTML 503 + excel/health 503 persist — both "offline/not-configured", not crashes |
| F-06 device on older code | **RESOLVED** (v2 ran newest branch) |
| F-07 clipped header labels | **VERIFIED FIXED** |
| F-08 data in `-wal` side files | **PERSISTS.** sessions.db-wal 4.1MB, rsi.db-wal 1.3MB; bare `modesty checkpoint` = usage exit 2; db sizes identical before/after |
| F-09 max_tokens not honored | **CONFIRMED at both effort levels.** high: 10→190, 64→149. medium: 10→55, 64→23, 512→9, 2048→9 |

## v2-only results worth keeping

- API sweep 104 routes: 44×200, 41×405, 11×404, 5×400, 2×503, 1×timeout — **zero 5xx from fuzz (33 cases)**
- H-phase: concurrent reads all 200 (0.01–0.08s walls); SSE concurrency 0 empty/0 errors; H3 real-body suite ✓ (oneshot "PONG-H3", 400 empty, 413 huge, speculate SSE ✓, tts 503, push/tick/settings ✓)
- CLI: only bare-group usage exits (jobs/rsi/scope → exit 2 with usage text) — all 14 of v1's CLI probes failed exit -2 (binary missing from PATH; the run summary logged 10 as anomalies), fixed in v2 by using absolute paths
- System held steady across 379 sysmon samples: load1 1.83–3.35, basalt 26–48°C, VRAM 23582–24074 MiB (the AAR's "23.6–24.1 GB" uses a MiB/1000 convention), RSS 10.9–20.7 MiB (mean 17.0, no leak — first-third mean 18.6 vs last-third 15.7), journal_err 0 bytes
- perf_chat v2 median 970 ms vs v1's 3043 ms — **confounded**: different builds (v1 pre-fix vs 80f86f7) and different prompt sizes (v1 7170–11269 prompt tokens vs v2 3655–8575). Both runs' perf samples predate the 17:04 high→medium effort switch, so effort is *not* the difference; this is not a clean apples-to-apples speedup

## Still-open list after the collage

1. F-01 degraded health light (no memory service on device)
2. F-03 streaming contract (Jeff)
3. F-08 WAL side files + checkpoint subcommand
4. F-09 max_tokens cap not enforced end-to-end
5. N-03 `model` field silently ignored (no validation)
6. F-02 fix not yet implemented — only the fix *direction* is verified (unique session key per bridge request)