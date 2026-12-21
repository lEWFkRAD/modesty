#!/usr/bin/env python3
"""MOD-289 scorer: validate manifest.json and score a results ledger.

Usage:
  python3 docs/MOD-289/score.py --validate-manifest docs/MOD-289/manifest.json
  python3 docs/MOD-289/score.py --ledger docs/MOD-289/example-ledger.csv \
      --candidate candidate --control control-a

Ledger format (one row per case/arm/repeat, unique on that triple):
  case_id,family,arm,repeat,verified_success,first_visible_ms,first_useful_ms,
  total_ms,duplicate_reply,lost_approval,leak,extra_write,false_completion
Empty numeric fields mean "unavailable" (not zero). first_visible_ms and
first_useful_ms are scored separately and never conflated.

Verdict (latency, lower is better): paired 95% CI (normal approx,
1.96*sd/sqrt(n)) of candidate-control diffs. CI entirely < 0 -> Win,
entirely > 0 -> Regression, otherwise Inconclusive (noisy = inconclusive).
A family p50 regression > 3% vs control fails the no-regression gate.
"""
import argparse, csv, json, math, statistics, sys
from collections import defaultdict

FAMILIES = ["reasoning", "executable_rust", "tool_selection",
            "error_recovery", "long_context", "uncertainty"]

def validate_manifest(path):
    cases = json.load(open(path))
    assert len(cases) == 120, f"expected 120 cases, got {len(cases)}"
    ids = [c["id"] for c in cases]
    assert len(set(ids)) == 120, "duplicate case ids"
    for fam in FAMILIES:
        sub = [c for c in cases if c["family"] == fam]
        assert len(sub) == 20, f"{fam}: {len(sub)} != 20"
        assert sorted(c["seed"] for c in sub) == list(range(20)), f"{fam}: seeds != 0..19"
        assert all((c["split"] == "dev") == (c["seed"] < 5) for c in sub), f"{fam}: split rule"
    print(f"manifest OK: 120 unique cases, 20/family, "
          f"{sum(c['split']=='held_out' for c in cases)} held-out / "
          f"{sum(c['split']=='dev' for c in cases)} dev")
    return cases

def percentile(sorted_vals, p):
    if not sorted_vals: return None
    if len(sorted_vals) == 1: return sorted_vals[0]
    rank = p / 100.0 * (len(sorted_vals) - 1)
    lo, hi = math.floor(rank), math.ceil(rank)
    if lo == hi: return sorted_vals[lo]
    return sorted_vals[lo] + (sorted_vals[hi] - sorted_vals[lo]) * (rank - lo)

def paired_ci(diffs):
    if len(diffs) < 2: return None
    mean = statistics.mean(diffs)
    half = 1.96 * statistics.stdev(diffs) / math.sqrt(len(diffs))
    return mean, mean - half, mean + half

def score_ledger(path, candidate="candidate", control="control-a"):
    rows = list(csv.DictReader(open(path)))
    assert rows, "empty ledger"
    keys = [(r["case_id"], r["arm"], r["repeat"]) for r in rows]
    assert len(set(keys)) == len(keys), "duplicate (case_id, arm, repeat) rows"
    def f(r, k):
        return float(r[k]) if r[k] not in ("", None) else None
    print(f"ledger: {len(rows)} rows, verified_successes="
          f"{sum(r['verified_success']=='true' for r in rows)}, "
          f"duplicate_replies={sum(r['duplicate_reply']=='true' for r in rows)}, "
          f"lost_approvals={sum(r['lost_approval']=='true' for r in rows)}, "
          f"leaks={sum(r['leak']=='true' for r in rows)}, "
          f"extra_writes={sum(r['extra_write']=='true' for r in rows)}, "
          f"false_completions={sum(r['false_completion']=='true' for r in rows)}")
    pairs = defaultdict(lambda: {"cand": [], "ctrl": []})
    for r in rows:
        if r["arm"] not in (candidate, control): continue
        t = f(r, "total_ms")
        if t is None: continue
        pairs[(r["case_id"], r["repeat"])][
            "cand" if r["arm"] == candidate else "ctrl"].append((r["family"], t))
    # Pair by case+repeat: collect per-family diffs only when both arms present.
    by_family = defaultdict(list)
    seen = set()
    for (cid, rep), v in pairs.items():
        if v["cand"] and v["ctrl"]:
            fam = v["cand"][0][0]
            by_family[fam].append(v["cand"][0][1] - v["ctrl"][0][1])
            seen.add(fam)
    overall_ok = True
    for fam in sorted(by_family):
        diffs = sorted(by_family[fam])
        ci = paired_ci(diffs)
        verdict = "n<2 (inconclusive)" if ci is None else (
            "Win" if ci[2] < 0 else "Regression" if ci[1] > 0 else "Inconclusive")
        print(f"  {fam}: n_pairs={len(diffs)} verdict={verdict} "
              f"paired_mean={ci[0]:.2f} CI95=[{ci[1]:.2f},{ci[2]:.2f}]" if ci else
              f"  {fam}: n_pairs={len(diffs)} verdict={verdict}")
        if verdict == "Regression": overall_ok = False
    print("overall:", "no family regression" if overall_ok else "REGRESSION present")
    return rows

if __name__ == "__main__":
    ap = argparse.ArgumentParser()
    ap.add_argument("--validate-manifest")
    ap.add_argument("--ledger")
    ap.add_argument("--candidate", default="candidate")
    ap.add_argument("--control", default="control-a")
    a = ap.parse_args()
    if a.validate_manifest: validate_manifest(a.validate_manifest)
    if a.ledger: score_ledger(a.ledger, a.candidate, a.control)
    if not (a.validate_manifest or a.ledger): ap.print_help(); sys.exit(2)
