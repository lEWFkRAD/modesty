# Modesty Stress Battery — Collage Manifest

**Generated:** 2026-12-15  
**Source runs:** v1 (2026-12-14, peer-host) + v2 (2026-12-15, peer-host)  
**Base:** v2 (newer, more complete run)

## Merge Strategy

### Superseded v1 files (omitted)
These v1 files were superseded by v2 versions — v2 has more data, better structure, or both:

| v1 file | v2 replacement | Reason |
|---------|----------------|--------|
| api_sweep.jsonl (71 lines) | api_sweep.jsonl (104 lines) | v2 has 33 more measurements (+46%) + ctype field; v1 route set is a strict subset (verified) |
| binary_identity.jsonl (1 line) | binary_identity.jsonl (2 lines) | v2 has 2 builds |
| bugs.md (12 lines) | bugs.md (44 lines) | v2 has 3.7x more bug reports |
| cli.jsonl (14 lines) | cli.jsonl (15 lines) | v2 uses absolute-path cmds + wall_s/stdout/stderr fields; v1's bare `modesty` probes all failed exit -2 (binary not on PATH) |
| config.toml.snapshot (24 lines) | config.toml.snapshot (24 lines) | identical |
| fuzz.jsonl (24 lines) | fuzz.jsonl (33 lines) | v2 has 37% more fuzz cases + ctype |
| journal_err.log (0 lines) | journal_err.log (0 lines) | both empty |
| journal_full.log (4 lines) | journal_full.log (6 lines) | v2 has more journal entries |
| progress.log (41 lines) | progress.log (133 lines) | v2 has 3.2x more progress entries |

### Merged v1+v2 files (v1 data appended, tagged `run: "v1"`)
These files exist in both runs but v1 has unique/more data. v1 lines are tagged with `"run": "v1"` for provenance:

| File | v1 lines | v2 lines | Merged total |
|------|---------|---------|--------------|
| perf_chat.jsonl | 33 | 24 | 57 |
| soak_health.jsonl | 16 | 4 | 20 |
| sysmon.jsonl | 556 | 379 | 935 |
| db_sizes.jsonl | 5 | 2 | 7 |

**Note:** v2 versions of these files have additional fields (`build`, `stream`, `phase`, `tag`, `sizes` dict, `modesty_fdsize`, etc.). v1 lines lack these fields but contain valid measurement data from the older run.

### v1-only files (copied with `v1_` prefix)
These files exist only in v1 — no v2 equivalent. Copied as-is with `v1_` prefix:

- `v1_approval_test.py` + `v1_approval_test_result.log` — approval loop test (v2 has `approval_test.jsonl` in different format)
- `v1_cli_fixed.log` — fixed CLI status output (v2 has `cli.jsonl` in different format)
- `v1_conc_sweep.py` + `v1_conc_sweep_result.log` — concurrency sweep (v2 has `conc_sweep.jsonl`)
- `v1_conc_test.py` + `v1_conc_test_result.json` — concurrent test (v2 has `conc_trial.jsonl`)
- `v1_deny_test.py` + `v1_deny_test_result.log` — deny-path test (no v2 equivalent)
- `v1_extract_data.py` — utility script for api_sweep analysis
- `v1_sse_timing.py` + `v1_sse_timing_result.json` — SSE timing (v2 has `h2_stream.jsonl`)
- `v1_stress_runner.py` — original stress runner (v2 has `stress_runner_v2.py`)
- `v1_sustained_test.py` + `v1_sustained_test_result.log` — sustained long-gen test (no v2 equivalent)

### v2-only files (kept as-is)
All v2 files are preserved unchanged, including:
- AAR-20261215.md (after-action review)
- build_identity.jsonl, checkpoint_run.jsonl
- conc_sweep.jsonl, conc_sweep_aggregate.jsonl, conc_trial.jsonl
- h1_concurrent_reads.jsonl, h2_stream.jsonl, h2_stream_aggregate.jsonl, h3_bodies.jsonl
- i1_ladder.jsonl, i3_empty_isolation.jsonl, i4_cache_probe.jsonl, i5_oai_stream.jsonl
- j1_session_isolation.jsonl, j2_cancel_timing.jsonl, j2_cancel_timing_verdict.jsonl
- phase_h.py, phase_i.py, phase_j.py + stdout logs
- summary_h.json, summary_i.json, summary_j.json
- stress_runner_v2.py, dashboard.py, analyze_empty.py
- All other v2 files

### v1 summary.json (kept separately)
- `summary_v1.json` — v1 run summary (94 lines, different structure from v2's summary.json)

## File Count
- **Total entries in collage:** 69 (67 data files + MANIFEST.md + COLLAGE-REPORT.md; `__pycache__` removed)
- **v2 base files:** 48
- **Merged files (v1+v2):** 4
- **v1-only files (prefixed):** 15
- **v1 summary (separate):** 1 (included in the 67 data files)
- **Omitted v1 files (superseded):** 9

## Provenance
- v1 lines in merged JSONL files are tagged with `"run": "v1"`
- v2 lines have no `run` tag (they're the base)
- All v1-only files have `v1_` prefix for easy identification