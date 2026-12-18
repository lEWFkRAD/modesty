#!/usr/bin/env python3
import json, os
os.chdir(os.path.expanduser("~/work/modesty-stress-20261215"))
# Is the empty-200 always the FIRST request (i=0) in each trial?
slots = []
for l in open("conc_trial.jsonl"):
    j = json.loads(l)
    if j["status"] == 200 and j.get("usage", {}).get("completion_tokens", -1) == 0:
        slots.append((j["N"], j["trial"], j["i"], j["latency_ms"]))
for s in slots:
    print(f"N={s[0]} trial={s[1]} slot_i={s[2]} EMPTY-200 latency={s[3]}ms")
print(f"total empty-200s: {len(slots)}")
# also: what does a SERVED request look like (latency distribution)?
served = []
for l in open("conc_trial.jsonl"):
    j = json.loads(l)
    if j["status"] == 200 and j.get("usage", {}).get("completion_tokens", 0) > 0:
        served.append(j["latency_ms"])
served.sort()
print(f"served latencies ms: min={served[0]} med={served[len(served)//2]} max={served[-1]} n={len(served)}")