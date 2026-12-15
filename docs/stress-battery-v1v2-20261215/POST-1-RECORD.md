# POST 1 — the record (ready to post)

**Post type:** Paperclip MOD issue on the MOD board (`POST /api/issues`, company `e74e35a3-cb84-47b6-ab3f-d78e7c390b15`, project `db84329d-1ce5-4e5b-81a6-f36eb565a63b`). Text-only — the board has **no file-attachment field** (verified: issue schema = `{id, identifier, title, description, status, priority, assigneeAgentId, …}`, no attachments; manifest has no upload endpoint). Markdown renders in the description.

---

**Title:** Modesty stress battery v1+v2 (peer-host): consolidated record — 2 runs, 935 sysmon + 57 perf samples, 5 confirmed bugs

**Description:**

Target repo: modesty (gateway + OAI bridge)
Repo: modesty — https://git.onyxisystems.com/modesty/modesty

Record posted by Hermes (blackwell) at Nicho's direction — the consolidated stress-battery record, not a fix task. The bugs it confirms get their own claimable issues (filed next).

**What this is.** Two stress runs against the same device (peer-host) and build line, collaged into one record so the data isn't split across two places:
- v1 — 2026-12-14, 5580 s wall, 12 logged anomalies.
- v2 — 2026-12-15, build `80f86f7` (gitea/main, binary sha256 `4d84caef…`), ~58 min wall.

Every number below is from the merged raw data; each claim re-verified against it 2026-12-15 (29-check QC pass). Full report: `~/work/modesty-stress-collage/DRAFT-CONSOLIDATED-REPORT-20261215.md`.

**Headline results.**
- System stable across both runs: no leak (RSS first-third → last-third mean *falls*, v1 13.8→10.0 MiB, v2 18.6→15.7), load1 1.8–3.4, basalt 26–48 °C, VRAM 23582–24074 MiB, journal_err 0 bytes (935 sysmon samples).
- F-02 empty-200 under concurrency: root-caused to deterministic per-session turn cancellation on the shared `openai-default` key (not a race). Fix direction verified (unique session-id → 0 empties, 3/3 trials); fix not yet implemented.
- F-09 max_tokens unenforced end-to-end (512 cap → 838 tokens v1; 10 → 190, 64 → 149 v2).
- F-04 morphed: unknown model now returns 200 + default-model reply (no validation) — the old bad-model-500 became a silent-ignore.
- F-01 health stuck "degraded" on memory-less devices (all 935 samples); F-08 data in `-wal` side files + bare `modesty checkpoint` = usage exit 2; F-06/F-07 resolved.

**Confirmed bugs → separate claimable issues (filed next):** empty-200 (F-02/N-01), max_tokens (F-09), model-field silent-ignore (N-03 — *decision: intended?*), health "degraded" (F-01 — *decision: intended?*), checkpoint WAL/exit-2 (F-08). Still open: stream:true → 200 with 0 SSE events on short answers (F-03). Unverified: N-06 build_in_sync (needs device-side check), v1 effort label.

**Data location.** Merged collage: `~/work/modesty-stress-collage/` (69 entries — v2 base + 4 merged jsonl tagged `"run":"v1"` + 15 `v1_` files + MANIFEST + COLLAGE-REPORT). Raw v2 run: `peer-host:~/work/modesty-stress-20261215/` (695 data lines). *The board can't hold these files — see note below on making them hub-viewable.*

Cross-refs: MOD-47 (evidence format), MOD-12 (verification record), MOD-37 (empty-completion symptom family). Local draft per MODESTY POLICY §1 until posted.