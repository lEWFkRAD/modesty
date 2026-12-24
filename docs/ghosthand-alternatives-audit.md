# Ghosthand vs. the six Skydive alternatives — audit & improvement plan

Date: 2026-12-17. Source repos shallow-cloned to `~/.hermes/cache/scratch/ghosthand-alts/`.
Our stack: `~/modesty/scripts/ghosthand_daemon.py`, `ghosthand_math.py`, `dexter_pointer_mcp.py`, `ghosthand_limb.py`, CuaGate `:8015` in `tool_waves.rs`.

## What each alternative actually is (verified from source)

| Repo | License | Platforms | Core mechanism |
|---|---|---|---|
| **freefall** | MIT | macOS 14+ (Win/Linux preview) | Two-tier: big model **plans**, a **fast decision model** handles quick judgments; streams screen+voice and **starts acting while you are still talking**; background mode (acts without moving the real pointer); MCP server; `ChangeGate` (gray-thumbnail diff, threshold 1.5 + 2s heartbeat); `decide/local.py` = offline heuristic RISKY-regex fallback when the decider times out; `point/dexter.py` streams frames + a **virtual cursor** to a dexter-server and draws an arrow at the virtual point on each frame. |
| **localdive** | Apache-2.0 | macOS/Windows/Linux, fully local | **Decider = one forward pass over labeled action options, reading first-answer-token logprobs** (no free-text generation), converted to probabilities, then a **confidence gate** (`act_min_confidence`): above threshold → act, below → ask the user. The **language model runs only when words are needed** (an answer, text to type, a spoken status). Deixis grounding fallback when the a11y tree has nothing usable. Screenshots downscaled to `max_side` 1280. Checks for a screen change after each act, then captures the next state. |
| **opensky** | MIT | macOS/Windows/Linux | Voice or text; Gemini Live streaming, Codex, or offline Ollama+Whisper. Asks local approval before most model-proposed clicks/typed text/key combos; simple navigation runs without a prompt. |
| **altitude** | Apache-2.0 | macOS | Local-first; default brain is the **Claude Code CLI** (no API key). **Draws arrows and checklists over your apps** as visual feedback. Whisper (STT) + Kokoro (TTS) run on-device. |
| **opendive** | MIT | GNOME Wayland validated (Ubuntu 24.04) | **Watches changed screen frames at native resolution** (change detection), acts through XDG desktop portals, **visible lime beacon cursor**. |
| **OpenSkydive** | MIT | macOS | Three-tier: **direct command** (Swift parser + exact-label match, skips planner inference) / unique-label resolve / planner. **Optional Dexter refines the target locally.** Median **88 ms** from accepting `Click Star` as text to changing the note, including Apple Vision OCR. **Re-checks the target is still there before clicking.** "Preparation during speech" starts local work earlier. Guide/Review/Assist modes. |

## What Ghosthand already has (so we don't rebuild it)

From `ghosthand_math.py`: `TurboJpegEncoder` (SIMD JPEG ~2 ms), `ShmDisplayCapture` (zero-copy MIT-SHM), `fast_visual_diff` (L1 pixel-diff + exact `change_bbox`), `wait_until_settled` (optimal-stopping settle detector), `NccVisualCache` (ROI template cache that bypasses the VLM on repeat targets), `KalmanPointer2D` (jitter-free pointer), `DirectAtspiEngine` (libatspi2 click ~0.09 ms), `build_ui_salience_digest` (info-theoretic UI digest for Qwen4). Plus `dexter_pointer_mcp.py` (Dexter-1-0.8B grounding) and `ghosthand_limb.py` (remote Windows/macOS limbs).

So change detection, settle detection, NCC repeat-target caching, Kalman pointer, direct a11y click, and a UI digest are **already covered**. The gaps below are the real wins.

## Ranked improvements (steal these)

### 1. Fast labeled-option decider + confidence gate  ← biggest win
localdive/freefall's core trick: take the **big model off the per-action critical path**. The agent loop builds a short list of **labeled action options**; a small decider scores them in **one forward pass** reading **first-token logprobs** (no generation); a **confidence gate** decides act-vs-ask. Our CuaGate `:8015` is currently an LLM round-trip on every action.
- **Steal:** a `ghosthand_decider.py` that scores labeled options via one Barbatos forward pass + first-token logprobs, with a calibrated `act_min_confidence` gate. Below threshold → ask Jeff; above → act. This is the single highest-leverage change for "100x faster, well-informed."
- freefall's `decide/local.py` RISKY-regex is also worth stealing as a **zero-network conservative fallback** when the decider times out.

### 2. Act-while-talking / early transcription
freefall `audio/early.py` starts STT in the pause at the end of a request, before the recording ends; OpenSkydive does "preparation during speech." We have local STT/TTS lanes but no speculative early-STT or act-during-speech. Cuts perceived latency on the voice lane.

### 3. Downscale before the model call
localdive caps `max_side` 1280; freefall `fit_size`/`max_edge`. We send full-res SHM→JPEG. Capping the long edge before the model call cuts tokens and latency on the vision path.

### 4. Re-verify the target is still there before clicking
OpenSkydive re-checks the target exists at click time. We have `wait_until_settled` + `visual_diff`, but not an explicit "target still present" re-check immediately before dispatch. Cheap correctness win.

### 5. Visible overlay / ink layer for the user
altitude draws arrows + checklists over apps; opendive shows a lime beacon cursor; freefall draws a virtual arrow at the pointer Dexter sees. Gives Jeff a "see what it's doing" feedback layer on the real screen (we only have the `:8767` viewer).

### 6. Direct-command fast path
OpenSkydive's Swift parser + exact-label match skips planner inference entirely for known commands (`Circle Star`, `Click Star`). A small command table for Ghosthand's most-repeated actions would skip the model on those.

## Recommendation
Implement **#1** first (fast decider + confidence gate as a CuaGate fast path), then **#4** (cheap correctness), then **#3**. #2 and #5 are polish; #6 is a small table.

## Status: #1 DONE (2026-12-17)

**Built `ghosthand_decider.py`** (stdlib-only, 11 KB):
- Scores labeled action options in ONE Barbatos forward pass reading first-token logprobs (~22-34 ms)
- Calibrated confidence gate (`act_min_confidence=0.70`): above → act, below → ask
- Zero-network RISKY-regex fallback (stolen from freefall `decide/local.py`) when Barbatos is unreachable

**Fixed two bugs during build:**
1. `logprob or -1e9` treated `-0.0` as falsy, replacing the winning token with -1e9
2. Lowercase variants ('a') collided with uppercase ('A') after `.upper()`, overwriting the correct value

**Wired `cua_decide` into the daemon** as a new MCP tool:
- Observes the workspace via AT-SPI salience digest (~3 ms)
- Builds labeled action options from visible controls
- Scores them in one forward pass (~25 ms)
- Returns the chosen option (or 'ask' when below confidence gate / risky goal)

**Proven working:**
- Deterministic: 5/5 runs pick A at ~0.999 confidence (with real controls)
- Fast: ~22-34 ms decision (vs ~350-550 ms for a full model turn)
- Risk gate works: "delete" → ask even at 0.999 confidence
- Ambiguous → ask
- Empty workspace → wait/re-observe
- Live `cua_decide` tool responding through daemon MCP endpoint (`http://127.0.0.1:8767/mcp`)

**FULL E2E PROOF (2026-12-17, real GTK dialog on :99):**
1. `cua_decide` observed a live zenity dialog via AT-SPI (~12 ms digest), built 8 labeled options from real controls, picked **D = click OK at 0.9656 confidence in 124 ms** (one forward pass)
2. `cua_do` executed the click via `direct_c_atspi`: **dispatch 0.081 ms**, total elapsed 99.93 ms, background delivery (no focus steal)
3. The dialog closed (zenity exited) — the click landed
- Full observe → decide → act → verify cycle: **~224 ms** on a real GUI app (vs ~1,150 ms/action on the old hard path)
- Gotcha found: GTK apps launched on Xvfb need `WAYLAND_DISPLAY` unset + `GDK_BACKEND=x11`, else they render to the user's real Wayland session and never map a window on :99

**Next:** #4 (target re-check before clicking), then #3 (downscale to 1280 before model call). #2 and #5 are polish; #6 is a small table.