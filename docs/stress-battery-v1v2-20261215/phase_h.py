#!/usr/bin/env python3
"""Phase H — supplementary coverage for the modesty stress battery v2.

Waits for the main runner to finish phases A-G (progress.log: 'PHASE G done'),
then kills it (soak would add nothing beyond a shortened window) and runs:
  H1  concurrent read load on non-chat endpoints (N=4/8 x3 trials)
  H2  streaming concurrency on /api/chat-stream (F-02 on the SSE path)
  H3  real POST bodies on the new endpoints (oneshot/speculate/tts/push/tick/settings)
  H4  shortened 25-min soak (leak window with 5s sysmon)
Then stops early and writes summaries.
"""
import json, os, re, subprocess, threading, time, urllib.request, urllib.error
from datetime import datetime, timezone

BASE = "http://127.0.0.1:8790"
OUT = os.path.expanduser("~/work/modesty-stress-20261215")
T0 = time.time()
ANOM = []
LOCK = threading.Lock()
LAT = []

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
    obj = {"t": round(time.time() - T0, 1), "phase": "H", **obj}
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
            LAT.append(round((time.time() - t) * 1000, 1))
            return {"status": r.status, "latency_ms": round((time.time() - t) * 1000, 1),
                    "size": len(raw), "body": raw[:2000].decode("utf-8", "replace")}
    except urllib.error.HTTPError as e:
        try:
            raw = e.read()
        except Exception:
            raw = b""
        LAT.append(round((time.time() - t) * 1000, 1))
        return {"status": e.code, "latency_ms": round((time.time() - t) * 1000, 1),
                "size": len(raw), "body": raw[:2000] if False else raw[:2000].decode("utf-8", "replace")}
    except Exception as e:
        return {"status": 0, "latency_ms": round((time.time() - t) * 1000, 1),
                "size": 0, "body": "", "error": f"{type(e).__name__}: {e}"}

def http_stream(path, body=None, deadline_s=90):
    import socket
    t = time.time()
    try:
        s = socket.create_connection(("127.0.0.1", 8790), timeout=5)
        req_line = f"POST {path} HTTP/1.1\r\nHost: 127.0.0.1:8790\r\nContent-Type: application/json\r\nAccept: text/event-stream\r\nConnection: close\r\n"
        payload = json.dumps(body or {}).encode()
        req_line += f"Content-Length: {len(payload)}\r\n\r\n"
        s.sendall(req_line.encode() + payload)
        s.settimeout(deadline_s)
        data = b""
        first_line_t = None
        events = []
        while len(data) < 262144:
            chunk = s.recv(4096)
            if not chunk:
                break
            if first_line_t is None and b"\n" in chunk:
                first_line_t = round(time.time() - t, 2)
            data += chunk
            for line in chunk.split(b"\n"):
                line = line.strip()
                if line.startswith(b"data:"):
                    try:
                        events.append(json.loads(line[5:].decode("utf-8", "replace")).get("event", "?"))
                    except Exception:
                        events.append("unparsed")
        s.close()
        head = data[:200].decode("utf-8", "replace")
        status = 0
        if head.startswith("HTTP/"):
            try:
                status = int(head.split()[1])
            except Exception:
                status = 0
        return {"status": status, "wall_s": round(time.time() - t, 2), "ttft_s": first_line_t,
                "n_events": len(events), "event_kinds": sorted(set(events))[:10], "size": len(data),
                "body_head": head[:150]}
    except Exception as e:
        return {"status": 0, "wall_s": round(time.time() - t, 2), "ttft_s": None,
                "n_events": 0, "error": f"{type(e).__name__}: {e}", "size": 0, "body_head": ""}

# ---- sysmon continuation (5s) so the leak window stays dense across the runner swap
SYSMON_STOP = threading.Event()

def find_modesty_pid():
    for p in os.listdir("/proc"):
        if not p.isdigit():
            continue
        try:
            cmd = open(f"/proc/{p}/cmdline", "rb").read().decode("utf-8", "replace").split("\0")
            if len(cmd) >= 2 and cmd[0].endswith("modesty") and "serve" in cmd:
                return p
        except Exception:
            continue
    return None

def sysmon_loop():
    while not SYSMON_STOP.is_set():
        row = {"ts": now(), "phase": "H"}
        try:
            pid = find_modesty_pid()
            if pid:
                statm = open(f"/proc/{pid}/statm").read().split()
                row["modesty_rss_mib"] = round(int(statm[1]) * 4 / 1024, 1)
                try:
                    st = open(f"/proc/{pid}/status").read()
                    for line in st.splitlines():
                        if line.startswith("Threads:"):
                            row["modesty_threads"] = int(line.split()[1])
                except Exception:
                    pass
            mi = {}
            for line in open("/proc/meminfo"):
                if ":" in line:
                    k, v = line.split(":", 1)
                    mi[k.strip()] = int(v.strip().split()[0])
            row["mem_available_mib"] = round(mi.get("MemAvailable", 0) / 1024, 1)
            row["load1"] = float(open("/proc/loadavg").read().split()[0])
            h = http("GET", "/api/health", timeout=10)
            if h["status"] == 200:
                j = json.loads(h["body"])
                b = j.get("basalt", {})
                row.update(basalt_temp_c=b.get("temp_c"), basalt_vram_used_mib=b.get("vram_used_mib"), gw_status=j.get("status"))
            jl("sysmon.jsonl", row)
        except Exception as e:
            log(f"sysmon error: {e}")
        SYSMON_STOP.wait(5)

# ---- wait for main battery phases A-G to finish
def wait_for_main_phases():
    log("PHASE H: waiting for main battery phases A-G to complete…")
    while True:
        try:
            with open(os.path.join(OUT, "progress.log")) as f:
                content = f.read()
            if "PHASE G done" in content:
                m = re.search(r"start \(pid (\d+)", content)
                pid = m.group(1) if m else None
                log(f"PHASE G done detected; main runner pid={pid}")
                return pid
        except FileNotFoundError:
            pass
        time.sleep(15)

def kill_main_runner(pid):
    if not pid:
        return
    try:
        os.kill(int(pid), 15)  # SIGTERM: runner's finally writes summary.json
        log(f"sent SIGTERM to main runner {pid} (graceful: it writes summary.json)")
        time.sleep(8)
        if os.path.exists(f"/proc/{pid}"):
            os.kill(int(pid), 9)  # SIGKILL if still alive
            log(f"main runner {pid} still alive after grace; SIGKILL sent")
    except ProcessLookupError:
        log(f"main runner {pid} already gone")
    except Exception as e:
        log(f"kill failed: {e}")

# ---- H1: concurrent read load on non-chat endpoints
def h1_concurrent_reads():
    log("H1: concurrent read load — /api/health /api/sessions /api/audit /api/status (N=4/8 x3)")
    endpoints = ["/api/health", "/api/sessions", "/api/audit", "/api/status"]
    for n in (4, 8):
        for trial in range(3):
            results = []
            def rd(ep):
                r = http("GET", ep, timeout=20)
                results.append({"ep": ep, "status": r["status"], "latency_ms": r["latency_ms"]})
            t0 = time.time()
            ths = [threading.Thread(target=rd, args=(ep,)) for ep in endpoints for _ in range(n // len(endpoints) + (1 if n % len(endpoints) else 0))]
            ths = ths[:n]
            for t in ths:
                t.start()
            for t in ths:
                t.join(timeout=60)
            wall = round(time.time() - t0, 2)
            bad = [r for r in results if r["status"] != 200]
            slow = [r for r in results if r["latency_ms"] > 5000]
            jl("h1_concurrent_reads.jsonl", {"N": n, "trial": trial, "wall_s": wall,
                                              "results": results, "non200": len(bad), "slow": len(slow)})
            if bad:
                anomaly("h1_non200_under_concurrency", f"N={n} trial={trial}: {bad[:3]}")
            if slow:
                anomaly("h1_slow_read", f"N={n} trial={trial}: {slow[:3]}")
            log(f"H1 N={n} trial={trial}: wall={wall}s non200={len(bad)} slow={len(slow)}")
            time.sleep(2)

# ---- H2: streaming concurrency on /api/chat-stream (F-02 on the SSE path)
def h2_stream_concurrency():
    log("H2: /api/chat-stream concurrency — 1 baseline + 3 parallel")
    msg = "Reply with exactly: PONG-H2"
    base = http_stream("/api/chat-stream", {"message": msg}, deadline_s=90)
    base["variant"] = "baseline_single"
    jl("h2_stream.jsonl", base)
    log(f"H2 baseline: status={base['status']} wall={base.get('wall_s')}s events={base.get('n_events')}")
    results = []
    def stream_one(i):
        r = http_stream("/api/chat-stream", {"message": msg}, deadline_s=90)
        r["variant"] = f"parallel_{i}"
        jl("h2_stream.jsonl", r)
        results.append(r)
    t0 = time.time()
    ths = [threading.Thread(target=stream_one, args=(i,)) for i in range(3)]
    for t in ths:
        t.start()
    for t in ths:
        t.join(timeout=120)
    wall = round(time.time() - t0, 2)
    empties = [r for r in results if r["status"] == 200 and r.get("n_events", 0) == 0]
    errs = [r for r in results if r["status"] != 200]
    jl("h2_stream_aggregate.jsonl", {"wall_s": wall, "empties": len(empties), "errs": len(errs),
                                      "walls": [r.get("wall_s") for r in results]})
    if empties:
        anomaly("h2_stream_empty_200", f"{len(empties)}/3 parallel chat-stream returned 200 with zero events")
    if errs:
        anomaly("h2_stream_err", f"{len(errs)}/3 parallel chat-stream non-200: {[r['status'] for r in errs]}")
    log(f"H2 done: wall={wall}s empties={len(empties)} errs={len(errs)}")

# ---- H3: real POST bodies on the new endpoints
def h3_new_endpoint_bodies():
    log("H3: POST bodies on new endpoints (oneshot/speculate/tts/push/tick/settings)")
    cases = [
        ("oneshot_valid", "POST", "/api/oneshot", {"prompt": "Reply with exactly: PONG-H3", "max_tokens": 32}, 200, 90),
        ("oneshot_empty_prompt", "POST", "/api/oneshot", {"prompt": ""}, 400, 15),
        ("oneshot_huge_prompt", "POST", "/api/oneshot", {"prompt": "x" * 70000}, 413, 30),
        ("speculate_valid", "POST", "/api/speculate", {"message": "Reply with exactly: PONG-H3", "k": 2}, None, 60),
        ("voice_tts_valid", "POST", "/api/voice/tts", {"text": "Hello from the stress battery", "voice": "joi"}, None, 45),
        ("push_register_bad_token", "POST", "/api/push/register", {"token": "battery-test-token", "platform": "test"}, 400, 15),
        ("watch_tick_empty", "POST", "/api/watch/tick", {}, None, 20),
        ("settings_post_empty", "POST", "/api/settings", {}, None, 15),
    ]
    for name, method, path, body, expect, timeout in cases:
        if path == "/api/speculate":
            res = http_stream(path, body, deadline_s=timeout)
        else:
            res = http(method, path, body=body, timeout=timeout)
        rec = {"case": name, "method": method, "path": path, "expect": expect,
               "status": res["status"], "latency_ms": res.get("latency_ms"),
               "body_head": res.get("body", res.get("body_head", ""))[:200]}
        if res.get("error"):
            rec["error"] = res["error"]
        jl("h3_bodies.jsonl", rec)
        if expect is not None and res["status"] != expect:
            anomaly("h3_contract_mismatch", f"{name}: expected {expect}, got {res['status']} {rec['body_head'][:100]}")
        elif res["status"] >= 500:
            anomaly("h3_5xx", f"{name}: {res['status']} {rec['body_head'][:120]}")
        log(f"H3 {name}: {res['status']} ({res.get('latency_ms')}ms)")
        time.sleep(1.5)

# ---- H4: shortened soak (25 min) then stop early
def h4_soak():
    log("H4: shortened soak — 25 min, light load every 5 min, sysmon 5s continues")
    end = time.time() + 25 * 60
    i = 0
    while time.time() < end:
        time.sleep(min(300, max(30, end - time.time())))
        if time.time() >= end:
            break
        i += 1
        r = http("POST", "/v1/chat/completions",
                 body={"model": "humility", "messages": [{"role": "user", "content": "Reply with exactly: PONG-H4"}], "max_tokens": 32},
                 timeout=120)
        jl("perf_chat.jsonl", {"variant": "h4_soak", "i": i, "status": r["status"],
                                 "latency_ms": r.get("latency_ms"), "body_head": r.get("body", "")[:150]})
        h = http("GET", "/api/health", timeout=10)
        jl("soak_health.jsonl", {"status": h["status"], "latency_ms": h.get("latency_ms")})
        log(f"H4 soak tick {i}: oai={r['status']} health={h['status']}")

def pctl(data, p):
    if not data:
        return None
    s = sorted(data)
    idx = int(round((p / 100.0) * (len(s) - 1)))
    k = max(0, min(len(s) - 1, idx))
    return s[k]

def write_summaries():
    # regenerate the main runner's summary.json if it never got to write it (killed mid-soak)
    try:
        with open(os.path.join(OUT, "summary.json")):
            pass
        have_main_summary = True
    except FileNotFoundError:
        have_main_summary = False
    if not have_main_summary:
        # rebuild from the jsonl files + bugs.md
        anomalies = []
        try:
            for line in open(os.path.join(OUT, "bugs.md")):
                m = re.match(r"- \*\*(.+?)\*\* \(\+(\d+)s\): `(.*)`", line)
                if m:
                    anomalies.append({"kind": m.group(1), "t": int(m.group(2)), "detail": m.group(3)[:300]})
        except Exception:
            pass
        lat_all = []
        for fn in ("api_sweep.jsonl", "fuzz.jsonl", "perf_chat.jsonl", "h1_concurrent_reads.jsonl", "h3_bodies.jsonl"):
            try:
                for line in open(os.path.join(OUT, fn)):
                    try:
                        j = json.loads(line)
                        if j.get("latency_ms") is not None:
                            lat_all.append(j["latency_ms"])
                    except Exception:
                        pass
            except FileNotFoundError:
                pass
        counts = {}
        for fn in os.listdir(OUT):
            if fn.endswith(".jsonl"):
                try:
                    counts[fn] = sum(1 for _ in open(os.path.join(OUT, fn)))
                except Exception:
                    counts[fn] = 0
        summary = {"regenerated_by": "phase_h", "elapsed_note": "main runner killed after PHASE G done",
                   "anomalies": anomalies, "latency_p50_ms": pctl(lat_all, 50),
                   "latency_p95_ms": pctl(lat_all, 95), "latency_p99_ms": pctl(lat_all, 99),
                   "latency_n": len(lat_all), "files": counts}
        with open(os.path.join(OUT, "summary.json"), "w") as f:
            json.dump(summary, f, indent=2, default=str)
        log(f"summary.json regenerated: {len(anomalies)} anomalies, p50={summary['latency_p50_ms']}ms p95={summary['latency_p95_ms']}ms p99={summary['latency_p99_ms']}ms")
    h_summary = {"phase_h_elapsed_s": round(time.time() - T0, 1), "anomalies": ANOM,
                 "latency_p50_ms": pctl(LAT, 50), "latency_p95_ms": pctl(LAT, 95), "latency_n": len(LAT)}
    with open(os.path.join(OUT, "summary_h.json"), "w") as f:
        json.dump(h_summary, f, indent=2, default=str)
    log(f"=== phase H complete: {h_summary['phase_h_elapsed_s']}s, {len(ANOM)} anomalies — battery stopped early per owner instruction ===")

def main():
    log("=== phase H supervisor start ===")
    mon = threading.Thread(target=sysmon_loop, daemon=True)
    mon.start()
    pid = wait_for_main_phases()
    kill_main_runner(pid)
    try:
        h1_concurrent_reads()
        h2_stream_concurrency()
        h3_new_endpoint_bodies()
        h4_soak()
    except Exception as e:
        anomaly("phase_h_crash", f"{type(e).__name__}: {e}")
        import traceback
        log(traceback.format_exc())
    finally:
        SYSMON_STOP.set()
        mon.join(timeout=15)
        write_summaries()

if __name__ == "__main__":
    main()