# Glide vs Ghosthand — head-to-head audit

Date: 2026-12-17. Source: `wrong-nebula/glide` shallow-cloned to `~/.modesty/scratch/audit/glide` (commit `bfecd2e`, repo created same morning, 1 push, 17 stars, MIT, 47 Swift files / 11,645 LOC, 83 self-tests in a 352-line test file). Ghosthand facts from `~/modesty/docs/ghosthand-alternatives-audit.md`, `scripts/ghosthand_*.py`, and MEMORY.md Tier 0.

## Verdict up front

Glide is not a Ghosthand replacement. It is macOS-only, has no Qwen4 reasoning layer, no NCC visual grounding, and no remote limbs. But it independently converged on the exact architecture the alternatives audit recommended for Ghosthand (single-pass logprobs decider + confidence gate + deterministic-first escalation), and it ships two artifacts Ghosthand does not have: a T0–T2 deterministic grammar router and a deterministic outside-the-model SafetyGate. Those two are worth porting this week.

## Platform

| | Glide | Ghosthand |
|---|---|---|
| OS | macOS only (Apple Silicon) | Onyx-Linux (Xvfb :99 ghost workspace) |
| Runtime | Native Swift 6, zero Electron/Python | Python daemon + Rust harness + CUDA |
| Capture | ScreenCaptureKit, password-manager exclusion | MIT-SHM zero-copy, TurboJPEG SIMD ~2 ms |
| Input | CGEvent / AXPress | libatspi2 direct click ~0.09 ms, libXtst, KalmanPointer2D |
| Reasoning | Configurable provider; T4 decider is a small logprobs pass | Layer 1 Qwen4-35B on Barbatos + Dexter-1-0.8B grounding |

## Perception

Both stacks converged on the same perception shape: delta-only prompts, ROI-only image shipping, numbered element lists, stale-target guards.

- Glide: `AXLiveCache` (AXObserver push cache), `PerceptionEngine` auto-enables OCR when AX returns <2 elements, `FrameDiffer` 8×6 tile-diff via Accelerate vImage, ROI crop capped at 512 px, `annotateSetOfMark` numbered overlay, `deduplicateMerge` AX+OCR with deterministic top-to-bottom/left-to-right re-indexing (`assignIndices`).
- Ghosthand: NccVisualCache CUDA template matching is a stronger grounding primitive than Glide's tile-hash diff. Template matching survives small shifts and lighting; tile hashes do not. Ghosthand also has `wait_until_settled` and `fast_visual_diff` change_bbox, which Glide lacks as an explicit settle primitive.

Edge: Ghosthand on grounding robustness, Glide on perception ergonomics (dedup merge + deterministic numbering is cleaner).

## Decision engine

Near-identical pattern, independently built:

- Glide `DecisionEngine`: single-pass logprobs over numbered choices, `actMinConfidence` default **0.72**, below gate falls back to RISKY-regex / cloud escalation. Delegation modes: guide/review/assist/background/drive/dry-run.
- Ghosthand `ghosthand_decider.py`: single forward pass, first-token logprobs ~22–34 ms, confidence gate **0.70**, RISKY-regex fallback, Qwen4 escalation for open-ended tasks.

Ghosthand's version runs on a real 35B model on real hardware today. Glide's is a cleaner reference implementation of the same idea and its delegation-mode enum is worth copying into the Ghosthand/Modesty tool surface.

## Escalation

Glide's 7-tier ladder is its biggest structural advantage on paper:

- T0–T2 deterministic: multilingual scroll/nav phrases (9 languages hardcoded), "again"/"repeat"/"a little more" relative repeats, saved workflows, `raycast://` deeplinks, AXMenuBar, background AXPress. 0 tokens, ~0.1–40 ms.
- T3–T5: OCR on ANE, delta digest, ROI crop. T6: duplex voice with hardware AEC.

Ghosthand has no formal tier ladder. Trivial commands still go through the decider path. A `LocalCommandRouter` equivalent in the Ghosthand daemon would cut latency and token spend on the most common commands. This is the single biggest stealable gap.

Caveat: Glide's headline numbers (10.8 ms text-to-action median, 127.5 ms voice PTT) are self-reported on M1 across 11 commands. Not third-party verified, not comparable to Ghosthand's ~224 ms real-GTK E2E cycle.

## Execution and remote

- Glide: `InputExecutor`, `WindowManager` AX tiling, Apple Shortcuts bridge, `mdfind` Spotlight. Remote is a Tailscale iPhone mirror: `RemoteServer` binds strictly 127.0.0.1/::1 or Tailscale CGNAT/ULA (100.64.0.0/10), port 7842, `RemoteAuth`, PWA client, VideoToolbox + TileDiffEncoder streaming. Phone-view/control only.
- Ghosthand: `ghosthand_limb.py` drives remote Windows/macOS limbs through CuaGate :8015, unified daemon :8767 Streamable HTTP MCP with live viewer, cua-driver 26 tools eager, batched `cua_do(steps=[...])`.

Edge: Ghosthand. Remote limbs are a broader control surface than a phone mirror, and batched multi-step `cua_do` is better ergonomics than Glide's one-action-per-call MCP (9 tools: screen_snapshot, desktop_do, desktop_approve, desktop_find, desktop_guide, manage_windows, run_shortcut, show_numbers, stop_agent).

## Voice

Glide wins outright. FluidAudio Parakeet Ultra 0.6B on the ANE, 25 languages, two-pass streaming (fast pass then final transcript ~68–88 ms), PTT median 127.5 ms end-to-end, fallback to Apple Speech or loopback HTTP STT. Ghosthand has no voice layer at all. If Ghosthand ever grows a voice front door, this is the reference.

## Safety

Glide's `SafetyGate` is a real deterministic artifact outside the model:

- Blocks typing into `AXSecureTextField`, blocks self-clicks.
- Flags sensitive verbs (send/delete/pay/publish/rm -rf/cmd+q) for confirmation.
- `Esc Esc` emergency stop, stale-target re-verification on Allow Once (`desktop_approve` re-checks the target region before executing).
- Compositor exclusion list (1Password, Bitwarden, Apple Passwords, Keychain Access, Dashlane, KeePassXC, Glide itself), `SecretScrubber`, `KeychainStore`, cloud sharing OFF by default.

Ghosthand has CuaGate :8015 and human approval through Modesty, but no equivalent deterministic pre-execution gate as a shipped artifact. Port this next after the router.

## Maturity

- Glide: 5 hours old at audit time, single push, 17 stars, 0 issues. Code is clean and well-organized (GlideApp/GlideCore split, actor-isolated PerceptionEngine/MCPServer). Tests exist but are self-tests only. Claims unverified externally.
- Ghosthand: live on Onyx-Linux, integrated with Modesty + Barbatos + Dexter, proven on real GTK apps, E2E ~224 ms cycle measured in-house.

## Steal list for Ghosthand (priority order)

1. **T0–T2 deterministic grammar router** (LocalCommandRouter pattern): multilingual scroll/nav, relative repeats, saved workflows, deeplinks. Biggest latency/token win for common commands.
2. **SafetyGate as deterministic pre-execution gate**: secure-field block, sensitive-verb flags, emergency-stop combo, stale-target re-verify on approval.
3. **Stale-target re-verification via tile hash** before executing an approved action (`isTargetStale` pattern).
4. **AX+OCR dedup merge + deterministic numbering** for `ui_digest` output quality.
5. **Delegation-mode enum** (guide/review/assist/background/drive/dry-run) for the Ghosthand/Modesty tool surface.
6. **Two-pass streaming STT** if Ghosthand ever gets a voice front door.

## What Ghosthand keeps

Qwen4 reasoning layer, NCC visual grounding, remote limbs via CuaGate, batched cua_do, fleet integration, proven deployment. Glide validates the architecture; it does not replace it.