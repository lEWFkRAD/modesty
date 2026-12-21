# MOD-289 — Qualification harness (Barbatos + Modesty)

Additive only: no engine/harness behaviour changed. This lane gates
MOD-284..288; it does not implement them.

## Pinned bases

| Item | Pin |
|---|---|
| Modesty | `f1ce7abe` (`jeff/tui-gui-combined`) — worktree `~/model-tests/bm1213-MOD-289`, branch `local/bm1213-MOD-289` |
| Barbatos | `83fddf8` (read-only reference) |
| Workload | `docs/MOD-289/manifest.json` — 120 cases, 6 families × 20 seeds, deterministic (same seed → same case) |
| Model / settings / schema bytes | **TODO live phase** — record before any live run; not pinned by this lane |

## Files

- `crates/modesty-core/src/bm_qualify.rs` — manifest generation/validation,
  fake loopback SSE server + parser, approval gate, run verifier, paired scorer,
  ledger parser. Tests: `cargo test --locked --offline -j2 -p modesty-core --lib bm_qualify`
- `crates/modesty-core/tests/bm_qualify.rs` — integration check that the
  committed `manifest.json` on disk matches the 120/20-per-family contract.
- `docs/MOD-289/manifest.json` — generated manifest (dev: seeds 0–4,
  held-out: seeds 5–19; scoring uses held-out only).
- `docs/MOD-289/score.py` — manifest validation + paired p50/p95, 95% CI,
  verdicts from a results ledger.
- `docs/MOD-289/example-ledger.csv` — synthetic 6-family × 2 arms × 2 repeats
  example (mirrors the Rust synthetic-subset test).

## What the harness covers (offline, no live engine)

- Fake loopback SSE (`127.0.0.1:0`): duplicate chunk ids deduped to one
  visible copy, early close (no `[DONE]` / no `finish_reason`) is **not** a
  false completion, error chunks recorded, parallel branches both complete.
- Approval resume: tool-call turn → approve → second stream final answer;
  denial → no file effect applied, snapshots/permissions unchanged.
- Verifier: exactly one final answer, non-empty visible output,
  `completion_reason == "stop"`, actual file effects match expected (no
  extra/missing writes), permissions unchanged, no duplicate replies.
- Scoring: paired by case/family (not preferred tool name), unique
  `(case, arm, repeat)` rows, first-visible vs first-useful-action kept
  separate, p50/p95, paired 95% CI (normal approx). Win = CI entirely
  below zero (lower latency); noisy CI straddling zero = **inconclusive**;
  any family p50 regression > 3% fails the gate. Target: win vs both
  controls, interval excluding no-improvement.
- Arms separate cost: `control-a`, `control-b`, `candidate`,
  `instrumentation-only`, `harness-only`, `engine-only`, `combined`.
- Public counters carry counts only — no prompts, no case/session IDs.

## Still needs live runs (TODO — explicit approval required before release)

- Concurrency **1 / 2 / 4 / 6 / 8** (no shared-load timing claims).
- Long-context prompts **32K and 128K** (manifest already encodes both;
  warm chains only where deliberate).
- Real engine/Barbatos runs for all 120 held-out cases, sampled trials +
  deterministic replay, mixed foreground/background, refusals / stale
  answers / failed effects / timeouts at scale.
- Independent review before release; explicit approval for isolated live
  benchmarking and deployment.

## Synthetic subset

One held-out case per family (seed 5), two repeats per arm, driven through
the fake SSE server + verifier + ledger + scorer in
`bm_qualify_synthetic_subset_end_to_end_six_families`. This proves the
pipeline end-to-end; it is **not** a quality claim about either build.
