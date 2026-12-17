#!/usr/bin/env python3
"""Reproduce the oai_concurrent_x2 empty-200 anomaly: fire N concurrent /v1/chat/completions."""
import json, time, threading, urllib.request

URL = "http://127.0.0.1:8790/v1/chat/completions"
results = []
lock = threading.Lock()

def fire(i):
    body = json.dumps({
        "model": "humility",
        "messages": [{"role": "user", "content": f"Reply with exactly: PONG-CONC-{i}"}],
        "max_tokens": 32,
    }).encode()
    req = urllib.request.Request(URL, data=body, headers={"Content-Type": "application/json"})
    t0 = time.time()
    try:
        r = urllib.request.urlopen(req, timeout=120)
        raw = r.read().decode()
        dt = (time.time() - t0) * 1000
        try:
            j = json.loads(raw)
            usage = j.get("usage", {})
            content = (j.get("choices") or [{}])[0].get("message", {}).get("content", "")
            fin = (j.get("choices") or [{}])[0].get("finish_reason", "")
        except Exception:
            usage, content, fin = {}, raw[:120], "?"
        with lock:
            results.append({"i": i, "status": r.status, "lat_ms": round(dt, 1),
                            "usage": usage, "fin": fin, "content": content[:60]})
    except Exception as e:
        with lock:
            results.append({"i": i, "error": str(e)[:120], "lat_ms": round((time.time() - t0) * 1000, 1)})

threads = [threading.Thread(target=fire, args=(i,)) for i in range(3)]
t0 = time.time()
for t in threads: t.start()
for t in threads: t.join()
print(json.dumps({"wall_s": round(time.time() - t0, 2), "results": sorted(results, key=lambda x: x["i"])}, indent=1))