#!/usr/bin/env python3
"""Phase J — F-02 follow-up: session-isolation verification + cancel-timing contract.

J1  session isolation: 2 concurrent /v1/chat/completions requests with DIFFERENT
    x-modesty-session-id headers. Code prediction (acquire_session_turn cancels only
    the SAME session's in-flight turn): both served, zero empties. This is Jeff's
    repro/fix-verification test.
J2  cancel-timing contract: staggered same-session requests; measure the cancelled
    request's unwind wall-time + response shape over N trials, tagged dataset.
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
    obj = {"t": round(time.time() - T0, 1), "phase": "J", **obj}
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

def live_effort():
    try:
        req = urllib.request.Request(BASE + "/api/health")
        with urllib.request.urlopen(req, timeout=10) as r:
            j = json.loads(r.read())
        return j.get("thinking_level") or (j.get("basalt") or {}).get("thinking_level") or "?"
    except Exception:
        return "?"

def raw_post(path, body, session_id=None, deadline_s=60):
    """POST via raw socket; returns status, wall_ms, completion/reasoning tokens, finish_reason."""
    t = time.time()
    payload = json.dumps(body).encode()
    head = (f"POST {path} HTTP/1.1\r\nHost: 127.0.0.1:8790\r\nContent-Type: application/json\r\n"
            f"Content-Length: {len(payload)}\r\nConnection: close\r\n").encode()
    if session_id:
        head += f"x-modesty-session-id: {session_id}\r\n".encode()
    head += b"\r\n"
    try:
        s = socket.create_connection(("127.0.0.1", 8790), timeout=5)
        s.settimeout(deadline_s)
        s.sendall(head + payload)
        data = b""
        while len(data) < 262144:
            chunk = s.recv(4096)
            if not chunk:
                break
            data += chunk
        s.close()
        status = 0
        h = data[:200].decode("utf-8", "replace")
        if h.startswith("HTTP/"):
            try:
                status = int(h.split()[1])
            except Exception:
                status = 0
        ct = rt = fr = None
        try:
            body_part = data.split(b"\r\n\r\n", 1)[1] if b"\r\n\r\n" in data else b""
            j = json.loads(body_part.decode("utf-8", "replace"))
            ct = j.get("usage", {}).get("completion_tokens")
            rt = (j.get("usage", {}).get("completion_tokens_details") or {}).get("reasoning_tokens")
            fr = (j.get("choices") or [{}])[0].get("finish_reason")
            content = (j.get("choices") or [{}])[0].get("message", {}).get("content", "")
        except Exception:
            content = ""
        return {"status": status, "wall_ms": round((time.time() - t) * 1000, 1),
                "completion_tokens": ct, "reasoning_tokens": rt, "finish_reason": fr,
                "content_len": len(content or ""), "size": len(data)}
    except Exception as e:
        return {"status": 0, "wall_ms": round((time.time() - t) * 1000, 1),
                "completion_tokens": None, "error": f"{type(e).__name__}: {e}", "size": 0}

MSG = "Reply with exactly: PONG-J"

# ---------------------------------------------------------------- J1: session isolation
def j1_session_isolation():
    effort = live_effort()
    log(f"J1: session isolation at effort={effort} — 2 concurrent requests, distinct session ids")
    for trial in range(3):
        results = []
        def fire(i):
            r = raw_post("/v1/chat/completions",                         {"model": "humility", "messages": [{"role": "user", "content": MSG}], "max_tokens": 32},
                         session_id=f"j1-iso-{trial}-{i}")
            r["slot"] = i
            results.append(r)
        ths = [threading.Thread(target=fire, args=(i,)) for i in range(2)]
        t0 = time.time()
        for t in ths: t.start()
        for t in ths: t.join(timeout=90)
        empties = [r for r in results if r["status"] == 200 and r.get("completion_tokens") == 0]
        served = [r for r in results if r.get("completion_tokens") and r["completion_tokens"] > 0]
        jl("j1_session_isolation.jsonl", {"trial": trial, "effort": effort,
                                          "wall_s": round(time.time() - t0, 2), "results": results,
                                          "empties": len(empties), "served": len(served)})
        log(f"J1 trial={trial}: empties={len(empties)}/2 served={len(served)}/2 "
            f"walls={[r['wall_ms'] for r in results]} cts={[r.get('completion_tokens') for r in results]}")
        if len(empties) > 0:
            anomaly("session_isolation_empty", f"distinct session ids still produced an empty-200 (trial {trial}) — cancellation is NOT session-scoped as predicted")
        time.sleep(1)

# ---------------------------------------------------------------- J2: cancel-timing contract
def j2_cancel_timing():
    effort = live_effort()
    log(f"J2: cancel-timing contract at effort={effort} — staggered same-session, 5 trials x 3 requests")
    unwinds = []
    for trial in range(5):
        results = []
        def fire(i):
            time.sleep(i * 0.3)
            r = raw_post("/v1/chat/completions",
                         {"model": "humility", "messages": [{"role": "user", "content": MSG}], "max_tokens": 32},
                         session_id="j2-cancel")
            r["slot"] = i
            results.append(r)
        ths = [threading.Thread(target=fire, args=(i,)) for i in range(3)]
        t0 = time.time()
        for t in ths: t.start()
        for t in ths: t.join(timeout=90)
        # slot 0 and 1 are the cancelled ones (each cancels the previous in-flight turn); slot 2 is served
        for r in results[:2]:
            unwinds.append(r)
        jl("j2_cancel_timing.jsonl", {"trial": trial, "effort": effort,
                                       "wall_s": round(time.time() - t0, 2), "results": results})
        log(f"J2 trial={trial}: cancel walls={[r['wall_ms'] for r in results[:2]]} "
            f"served_wall={results[2]['wall_ms']}ms served_ct={results[2].get('completion_tokens')}")
        time.sleep(1)
    if unwinds:
        walls = sorted(r["wall_ms"] for r in unwinds if r.get("wall_ms"))
        if walls:
            p50 = walls[len(walls) // 2]
            p95 = walls[int(len(walls) * 0.95)]
            log(f"J2 verdict: cancelled-turn unwind wall_ms n={len(walls)} p50={p50} p95={p95} min={walls[0]} max={walls[-1]}")
            jl("j2_cancel_timing_verdict.jsonl", {"n": len(walls), "p50_ms": p50, "p95_ms": p95,
                                                            "min_ms": walls[0], "max_ms": walls[-1], "effort": effort})

def main():
    log("=== phase J start (session isolation + cancel timing) ===")
    try:
        j1_session_isolation()
        j2_cancel_timing()
    except Exception as e:
        anomaly("phase_j_crash", f"{type(e).__name__}: {e}")
        import traceback
        log(traceback.format_exc())
    finally:
        summary = {"phase_j_elapsed_s": round(time.time() - T0, 1), "anomalies": ANOM}
        with open(os.path.join(OUT, "summary_j.json"), "w") as f:
            json.dump(summary, f, indent=2, default=str)
        log(f"=== phase J complete: {summary['phase_j_elapsed_s']}s, {len(ANOM)} anomalies ===")

if __name__ == "__main__":
    main()
