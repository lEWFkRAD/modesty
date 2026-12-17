import json
from collections import Counter

rows = [json.loads(l) for l in open("api_sweep.jsonl")]
print("API_SWEEP n=", len(rows))
print("status dist:", dict(Counter(r.get("status") for r in rows)))
for r in rows:
    if r.get("status") != 200:
        print("  ", r.get("status"), r.get("method"), r.get("path"))
print("---FUZZ---")
rows = [json.loads(l) for l in open("fuzz.jsonl")]
for r in rows:
    print("  ", r.get("case"), r.get("method"), r.get("path"), r.get("status"), str(r.get("body_head", ""))[:55])