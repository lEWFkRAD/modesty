#!/usr/bin/env python3
"""Measure SSE streaming behavior: time-to-first-event vs total wall, per endpoint."""
import json, time, urllib.request

def probe(endpoint, body):
    req = urllib.request.Request(f"http://127.0.0.1:8790{endpoint}",
                                 data=json.dumps(body).encode(),
                                 headers={"Content-Type": "application/json"})
    t0 = time.time()
    ttft = None
    n = 0
    kinds = []
    with urllib.request.urlopen(req, timeout=180) as r:
        for raw in r:
            line = raw.decode(errors="replace").strip()
            if not line:
                continue
            if ttft is None:
                ttft = time.time() - t0
            n += 1
            if line.startswith("data:"):
                try:
                    j = json.loads(line[5:])
                    k = j.get("event", "?")
                    if k not in kinds:
                        kinds.append(k)
                except Exception:
                    pass
    wall = time.time() - t0
    return {"endpoint": endpoint, "ttft_s": round(ttft, 2) if ttft else None,
            "wall_s": round(wall, 2), "n_lines": n, "event_kinds": kinds}

out = []
out.append(probe("/api/chat-stream", {"message": "Reply with exactly: PONG-SSE-TIME"}))
out.append(probe("/api/chat", {"message": "Reply with exactly: PONG-SSE-TIME"}))
print(json.dumps(out, indent=1))