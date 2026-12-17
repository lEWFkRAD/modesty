#!/usr/bin/env python3
"""Concurrency saturation sweep: for N concurrent /v1/chat/completions, count served vs empty-200."""
import json, threading, time, urllib.request

BASE = "http://127.0.0.1:8790"

def one(i, results):
    body = {"model": "humility", "messages": [{"role": "user", "content": f"Reply with exactly: PONG-C{i}"}],
            "max_tokens": 32, "stream": False}
    req = urllib.request.Request(BASE + "/v1/chat/completions", data=json.dumps(body).encode(),
                                 headers={"Content-Type": "application/json"})
    t0 = time.time()
    try:
        raw = urllib.request.urlopen(req, timeout=180).read().decode()
        j = json.loads(raw)
        u = j.get("usage") or {}
        ct = u.get("completion_tokens", 0)
        results[i] = {"i": i, "ms": round((time.time() - t0) * 1000, 1), "ct": ct,
                      "empty": ct == 0}
    except Exception as e:
        results[i] = {"i": i, "ms": round((time.time() - t0) * 1000, 1), "err": str(e)[:80]}

out = []
for N in [2, 4, 6, 8]:
    results = [None] * N
    ths = [threading.Thread(target=one, args=(i, results)) for i in range(N)]
    t0 = time.time()
    for t in ths: t.start()
    for t in ths: t.join()
    served = sum(1 for r in results if r and not r.get("empty") and r.get("ct", 0) > 0)
    empty = sum(1 for r in results if r and r.get("empty"))
    errs = sum(1 for r in results if r and r.get("err"))
    lats = sorted(r["ms"] for r in results if r and "ms" in r)
    out.append({"N": N, "served": served, "empty200": empty, "errs": errs,
                "wall_s": round(time.time() - t0, 1), "lat_ms": lats})
    print(json.dumps(out[-1]))
    time.sleep(3)

print("===SWEEP===")
print(json.dumps(out, indent=1))