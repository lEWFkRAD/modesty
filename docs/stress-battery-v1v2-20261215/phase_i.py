#!/usr/bin/env python3
"""Phase I — effort A/B (medium) + empty-200 isolation + caching probe.

Runs AFTER the effort switch to medium (config.toml thinking_level=medium, service restarted).
Every row is tagged with the live thinking_level read from /api/health so Jeff can A/B cleanly.

I1  max_tokens ladder (10/64/512/2048) at medium — mirrors phase B, tagged effort=medium
I2  reasoning-token ratio at medium (usage.completion_tokens_details.reasoning_tokens)
I3  empty-200 isolation: staggered starts vs simultaneous burst vs pre-warmed sockets
I4  repeated identical requests x10 — latency decay + cached_tokens accounting
I5  /v1/chat/completions stream:true concurrency (OAI SSE path, never tested concurrently)
"""
import json, os, socket, threading, time, urllib.request, urllib.error
from datetime import datetime, timezone

BASE = "http://127.0.0.1:8790"
OUT = os.path.expanduser("~/work/modesty-stress-20261215")
T0 = time.time()
ANOM = []
LOCK = threading.Lock()

def now():
    return datetime.now(timezone.utc).strftime("%H:%M:%S")

def log(msg):
    line = f"[{now()} +{int(time.time()-T0)}s] {msg}"
    print(line, flush=True)
    try:
        with open(os.path.join(OUT, "progress.log"), "a") as f:
            f.write(line + "\n")
    except Exception:
        pass

def jl(name, obj):
    obj = {"t": round(time.time() - T0, 1), "phase": "I", **obj}
    try:
        with open(os.path.join(OUT, name), "a") as f:
            f.write(json.dumps(obj, default=str) + "\n")
    except Exception as e:
        log(f"jl fail {name}: {e}")

def anomaly(kind, detail):
    with LOCK:
        ANOM.append({"kind": kind, "detail": str(detail)[:400]})
    log(f"ANOMALY[{kind}]: {str(detail)[:180]}")
    try:
        with open(os.path.join(OUT, "bugs.md"), "a") as f:
            f.write(f"- **{kind}** (+{int(time.time()-T0)}s): `{str(detail)[:350]}`\n")
    except Exception:
        pass

def http(method, path, body=None, timeout=30):
    data = json.dumps(body).encode() if body is not None else None
    req = urllib.request.Request(BASE + path, data=data, method=method)
    if data is not None:
        req.add_header("Content-Type", "application/json")
    t = time.time()
    try:
        with urllib.request.urlopen(req, timeout=timeout) as r:
            raw = r.read()
            return {"status": r.status, "latency_ms": round((time.time() - t) * 1000, 1),
                    "size": len(raw), "body": raw[:4000].decode("utf-8", "replace")}
    except urllib.error.HTTPError as e:
        try:
            raw = e.read()
        except Exception:
            raw = b""
        return {"status": e.code, "latency_ms": round((time.time() - t) * 1000, 1),
                "size": len(raw), "body": raw[:4000].decode("utf-8", "replace")}
    except Exception as e:
        return {"status": 0, "latency_ms": round((time.time() - t) * 1000, 1),
                "size": 0, "body": "", "error": f"{type(e).__name__}: {e}"}

def oai_chat(max_tokens, prompt, stream=False):
    body = {"model": "humility", "messages": [{"role": "user", "content": prompt}], "max_tokens": max_tokens}
    if stream:
        body["stream"] = True
    r = http("POST", "/v1/chat/completions", body=body, timeout=120)
    out = {"status": r["status"], "latency_ms": r.get("latency_ms"), "error": r.get("error", "")}
    try:
        j = json.loads(r["body"])
        out["usage"] = j.get("usage", {})
        out["finish_reason"] = (j.get("choices") or [{}])[0].get("finish_reason")
    except Exception:
        pass
    return out

def live_effort():
    r = http("GET", "/api/health", timeout=10)
    try:
        j = json.loads(r["body"])
        return j.get("thinking_level") or (j.get("basalt") or {}).get("thinking_level") or "?"
    except Exception:
        return "?"

# ---------------------------------------------------------------- I1+I2: effort A/B ladder
def i1_ladder():
    effort = live_effort()
    log(f"I1: max_tokens ladder at effort={effort} (10/64/512/2048)")
    for mt in (10, 64, 512, 2048):
        r = oai_chat(mt, "Reply with exactly: PONG-I1")
        usage = r.get("usage", {})
        ct = usage.get("completion_tokens")
        rt = (usage.get("completion_tokens_details") or {}).get("reasoning_tokens")
        rec = {"case": "ladder", "effort": effort, "max_tokens": mt, "status": r["status"],
               "latency_ms": r.get("latency_ms"), "completion_tokens": ct,
               "reasoning_tokens": rt, "finish_reason": r.get("finish_reason")}
        jl("i1_ladder.jsonl", rec)
        if ct is not None and ct > mt * 1.5:
            anomaly("maxtok_overrun", f"effort={effort} max_tokens={mt} -> completion_tokens={ct} (finish={r.get('finish_reason')})")
        log(f"I1 mt={mt}: {r['status']} completion={ct} reasoning={rt} ({r.get('latency_ms')}ms)")
        time.sleep(2)

# ---------------------------------------------------------------- I3: empty-200 isolation
def raw_post(path, body, prewarmed_socket=None, deadline_s=60):
    """POST via raw socket; optionally on a PRE-ESTABLISHED socket (connect first, send later)."""
    t = time.time()
    payload = json.dumps(body).encode()
    head = (f"POST {path} HTTP/1.1\r\nHost: 127.0.0.1:8790\r\nContent-Type: application/json\r\n"
            f"Content-Length: {len(payload)}\r\nConnection: close\r\n\r\n").encode()
    try:
        if prewarmed_socket is not None:
            s = prewarmed_socket
        else:
            s = socket.create_connection(("127.0.0.1", 8790), timeout=5)
        s.settimeout(deadline_s)
        s.sendall(head + payload)
        data = b""
        while len(data) < 262144:
            chunk = s.recv(4096)
            if not chunk:
                break
            data += chunk
        if prewarmed_socket is None:
            s.close()
        status = 0
        h = data[:200].decode("utf-8", "replace")
        if h.startswith("HTTP/"):
            try:
                status = int(h.split()[1])
            except Exception:
                status = 0
        # extract usage from SSE or JSON body
        ct = None
        rt = None
        fr = None
        try:
            body_part = data.split(b"\r\n\r\n", 1)[1] if b"\r\n\r\n" in data else b""
            if body_part.startswith(b"data:"):
                for line in body_part.split(b"\n"):
                    line = line.strip()
                    if line.startswith(b"data:"):
                        try:
                            j = json.loads(line[5:].decode("utf-8", "replace"))
                            if "usage" in j:
                                ct = j["usage"].get("completion_tokens")
                                rt = (j["usage"].get("completion_tokens_details") or {}).get("reasoning_tokens")
                        except Exception:
                            pass
            else:
                j = json.loads(body_part.decode("utf-8", "replace"))
                ct = j.get("usage", {}).get("completion_tokens")
                rt = (j.get("usage", {}).get("completion_tokens_details") or {}).get("reasoning_tokens")
                fr = (j.get("choices") or [{}])[0].get("finish_reason")
        except Exception:
            pass
        return {"status": status, "wall_ms": round((time.time() - t) * 1000, 1),
                "completion_tokens": ct, "reasoning_tokens": rt, "finish_reason": fr,
                "size": len(data)}
    except Exception as e:
        return {"status": 0, "wall_ms": round((time.time() - t) * 1000, 1),
                "completion_tokens": None, "error": f"{type(e).__name__}: {e}", "size": 0}

def i3_empty_isolation():
    effort = live_effort()
    msg = "Reply with exactly: PONG-I3"
    log(f"I3: empty-200 isolation at effort={effort} — staggered vs burst vs pre-warmed")
    # (a) staggered: 4 requests, 200ms apart, fresh sockets
    for trial in range(2):
        results = []
        def stag(i):
            time.sleep(i * 0.2)
            r = raw_post("/v1/chat/completions", {"model": "humility", "messages": [{"role": "user", "content": msg}], "max_tokens": 32})
            r["slot"] = i
            results.append(r)
        ths = [threading.Thread(target=stag, args=(i,)) for i in range(4)]
        t0 = time.time()
        for t in ths: t.start()
        for t in ths: t.join(timeout=90)
        empties = [r for r in results if r["status"] == 200 and r.get("completion_tokens") == 0]
        jl("i3_empty_isolation.jsonl", {"variant": "staggered_200ms", "trial": trial, "effort": effort,
                                         "wall_s": round(time.time() - t0, 2), "results": results, "empties": len(empties)})
        log(f"I3 staggered trial={trial}: empties={len(empties)}/4 slots={[r['slot'] for r in empties]}")
        time.sleep(1)
    # (b) burst: 4 simultaneous, fresh sockets
    for trial in range(2):
        results = []
        def burst(i):
            r = raw_post("/v1/chat/completions", {"model": "humility", "messages": [{"role": "user", "content": msg}], "max_tokens": 32})
            r["slot"] = i
            results.append(r)
        ths = [threading.Thread(target=burst, args=(i,)) for i in range(4)]
        t0 = time.time()
        for t in ths: t.start()
        for t in ths: t.join(timeout=90)
        empties = [r for r in results if r["status"] == 200 and r.get("completion_tokens") == 0]
        jl("i3_empty_isolation.jsonl", {"variant": "burst_simultaneous", "trial": trial, "effort": effort,
                                          "wall_s": round(time.time() - t0, 2), "results": results, "empties": len(empties)})
        log(f"I3 burst trial={trial}: empties={len(empties)}/4 slots={[r['slot'] for r in empties]}")
        time.sleep(1)
    # (c) pre-warmed: establish 4 sockets FIRST, then fire simultaneously
    for trial in range(2):
        sockets = []
        for i in range(4):
            try:
                s = socket.create_connection(("127.0.0.1", 8790), timeout=5)
                sockets.append(s)
            except Exception:
                sockets.append(None)
        time.sleep(0.5)  # let connections settle
        results = []
        def prewarmed(i):
            r = raw_post("/v1/chat/completions", {"model": "humility", "messages": [{"role": "user", "content": msg}], "max_tokens": 32},
                         prewarmed_socket=sockets[i])
            r["slot"] = i
            results.append(r)
        ths = [threading.Thread(target=prewarmed, args=(i,)) for i in range(4)]
        t0 = time.time()
        for t in ths: t.start()
        for t in ths: t.join(timeout=90)
        empties = [r for r in results if r["status"] == 200 and r.get("completion_tokens") == 0]
        jl("i3_empty_isolation.jsonl", {"variant": "prewarmed_sockets", "trial": trial, "effort": effort,
                                          "wall_s": round(time.time() - t0, 2), "results": results, "empties": len(empties)})
        log(f"I3 pre-warmed trial={trial}: empties={len(empties)}/4 slots={[r['slot'] for r in empties]}")
        time.sleep(1)

# ---------------------------------------------------------------- I4: caching probe
def i4_cache_probe():
    effort = live_effort()
    log(f"I4: identical-request x10 at effort={effort} — latency decay + cached_tokens accounting")
    lat, cached = [], []
    for i in range(10):
        r = oai_chat(32, "Reply with exactly: PONG-I4")
        usage = r.get("usage", {})
        ct = usage.get("completion_tokens")
        ctk = (usage.get("prompt_tokens_details") or {}).get("cached_tokens")
        lat.append(r.get("latency_ms"))
        cached.append(ctk)
        jl("i4_cache_probe.jsonl", {"i": i, "effort": effort, "status": r["status"],
                                      "latency_ms": r.get("latency_ms"), "completion_tokens": ct,
                                      "prompt_tokens": usage.get("prompt_tokens"), "cached_tokens": ctk})
        if i > 0:
            log(f"I4 i={i}: {r['status']} latency={r.get('latency_ms')}ms cached_tokens={ctk} prompt_tokens={usage.get('prompt_tokens')}")
        time.sleep(1.5)
    lat_ok = [x for x in lat if x]
    if lat_ok:
        decay = round((lat_ok[0] - lat_ok[-1]) / max(lat_ok[0], 1) * 100, 1)
        log(f"I4 verdict: first={lat_ok[0]}ms last={lat_ok[-1]}ms decay={decay}% | cached_tokens all zero: {all(c == 0 for c in cached if c is not None)}")
        if all(c == 0 for c in cached if c is not None):
            anomaly("cached_tokens_always_zero", "10 identical requests: prompt_tokens_details.cached_tokens=0 every time — KV/prompt caching not engaging (or not reported)")
        if decay > 30:
            anomaly("latency_decay_identical", f"identical requests decayed {decay}% first->last (caching or warmup effect)")

# ---------------------------------------------------------------- I5: OAI stream:true concurrency
def i5_oai_stream():
    effort = live_effort()
    log(f"I5: /v1/chat/completions stream:true concurrency at effort={effort}")
    msg = "Reply with exactly: PONG-I5"
    def one(i):
        body = {"model": "humility", "messages": [{"role": "user", "content": msg}], "max_tokens": 32, "stream": True}
        req = urllib.request.Request(BASE + "/v1/chat/completions", data=json.dumps(body).encode(), method="POST")
        req.add_header("Content-Type", "application/json")
        t = time.time()
        try:
            with urllib.request.urlopen(req, timeout=90) as r:
                raw = r.read()
                events = 0
                for line in raw.split(b"\n"):
                    if line.startswith(b"data:"):
                        events += 1
                jl("i5_oai_stream.jsonl", {"slot": i, "status": r.status, "wall_ms": round((time.time()-t)*1000,1),
                                                   "events": events, "effort": effort})
                log(f"I5 slot={i}: {r.status} events={events} wall={round((time.time()-t)*1000)}ms")
        except Exception as e:
            jl("i5_oai_stream.jsonl", {"slot": i, "status": 0, "error": f"{type(e).__name__}: {e}", "effort": effort})
            log(f"I5 slot={i}: ERROR {e}")
    # baseline single
    one(-1)
    time.sleep(1)
    ths = [threading.Thread(target=one, args=(i,)) for i in range(3)]
    for t in ths: t.start()
    for t in ths: t.join(timeout=120)
    log("I5 done")

def main():
    log("=== phase I start (effort A/B + empty-200 isolation + caching probe) ===")
    try:
        i1_ladder()
        i3_empty_isolation()
        i4_cache_probe()
        i5_oai_stream()
    except Exception as e:
        anomaly("phase_i_crash", f"{type(e).__name__}: {e}")
        import traceback
        log(traceback.format_exc())
    finally:
        summary = {"phase_i_elapsed_s": round(time.time() - T0, 1), "anomalies": ANOM}
        with open(os.path.join(OUT, "summary_i.json"), "w") as f:
            json.dump(summary, f, indent=2, default=str)
        log(f"=== phase I complete: {summary['phase_i_elapsed_s']}s, {len(ANOM)} anomalies ===")

if __name__ == "__main__":
    main()
