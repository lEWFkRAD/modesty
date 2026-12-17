- **http_5xx** (+4s): `GET /api/build-watch -> 503 <!doctype html><html><body style="background:#1b1b1f;color:#e9e6dd;font-family:sans-serif;padding:24px"><h3>Build Watch is offline</h3><p>Click <b>Sta`
- **http_5xx** (+6s): `GET /api/excel/health -> 503 {"error":"excel adapter token not configured"}`
- **http_timeout_or_conn_fail** (+45s): `GET /api/sentinels/stream -> TimeoutError: timed out`
- **maxtok_overrun** (+77s): `max_tokens=10 -> completion_tokens=190 (finish_reason=stop)`
- **maxtok_overrun** (+81s): `max_tokens=64 -> completion_tokens=149 (finish_reason=stop)`
- **cli_nonzero_exit** (+168s): `/home/peer-host/work/modesty/target/release/modesty jobs -> exit 2 Durable long-running jobs: journal-backed, resumable multi-hour tasks

Usage: modesty jobs [OPTIONS] <COMMAND>

Commands`
- **cli_nonzero_exit** (+169s): `/home/peer-host/work/modesty/target/release/modesty rsi -> exit 2 RSI telemetry, JSONL export, and closed-loop trainer

Usage: modesty rsi [OPTIONS] <COMMAND>

Commands:
  status     
  `
- **cli_nonzero_exit** (+171s): `/home/peer-host/work/modesty/target/release/modesty scope -> exit 2 Inspect Sovereign compartmented scopes (~/.modesty/scopes.toml)

Usage: modesty scope [OPTIONS] <COMMAND>

Commands:
  l`
- **h3_5xx** (+150s): `voice_tts_valid: 503 local TTS unavailable (use browser speech fallback)`
- **maxtok_overrun** (+0s): `effort=medium max_tokens=10 -> completion_tokens=55 (finish=stop)`
- **latency_decay_identical** (+41s): `identical requests decayed 45.7% first->last (caching or warmup effect)`

## ROOT CAUSE: F-02 empty-200 (found 2026-12-15, phase I + code read)

Not a race. Deterministic per-session turn cancellation:

- `acquire_session_turn` (modesty-core/src/runtime/mod.rs:1136) calls `ctrl.signal_cancel()` BEFORE acquiring the per-session turn lock — it cancels the in-flight turn on that session.
- All `/v1/chat/completions` requests without an `x-modesty-session-id` header share session key `"openai-default"` (artifacts.rs:930-937).
- So: request 2 arriving while request 1'"s turn is in flight CANCELS request 1's turn -> request 1 returns 200 with empty content, finish_reason "stop", zero usage. Remaining requests queue on the per-session lock and run to completion.
- Evidence matches perfectly: burst (simultaneous) = 1 empty (first arrival cancels the only turn started; later cancels are no-ops because the cancelling request has not acquired the lock yet); staggered 200ms = 3 empties each ~204ms wall (each arrival cancels the previous in-flight turn, which then unwinds and responds); last request always served.
- The chat-UI cancel-on-new-message behavior is fine for interactive chat; the OpenAI-compatible bridge inherits it silently. OpenAI semantics would expect 429/409 or full processing, never a silent empty 200.
- Fix options: (a) bridge auto-generates a unique session key per request unless caller supplies one; (b) return 409/429 when a concurrent request cancels an in-flight turn; (c) document the behavior.

Also: TIR=0 on the app scorecard is EXPECTED — config.toml line 4 has tir_mode = "off". Not a bug (though the system prompt may still reference TIR tools — minor prompt/config mismatch worth a look).

## Phase J verification (2026-12-15 16:50 UTC, effort=medium, 19.5s, 0 anomalies)

- J1 session isolation: 3/3 trials, 2 concurrent requests with DISTINCT x-modesty-session-id headers -> 0 empties, 2/2 served (ct 24-31). Confirms cancellation is session-scoped; the empty-200 only happens on the shared "openai-default" key. Fix-verification test for Jeff: auto-generate unique session key per bridge request.
- J2 cancel-timing contract: 10 cancelled-turn samples, unwind wall p50=303.3ms p95=304.2ms (min 302.2, max 304.2) — a cancelled turn returns 200-empty within ~303ms of cancellation, extremely consistent. Data: j1_session_isolation.jsonl, j2_cancel_timing.jsonl, j2_cancel_timing_verdict.jsonl.
