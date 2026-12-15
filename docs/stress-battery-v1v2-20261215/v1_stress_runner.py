#!/usr/bin/env python3
"""Modesty stress battery — peer-host — 2026-12-14.

Runs a ~95-minute continuous stress session against the local modesty gateway
(127.0.0.1:8790, backend humility via basalt tunnel :18085).
All data is appended to JSONL/log files under ~/work/modesty-stress-20261214/.
Nothing is posted anywhere; probes are read-only except small chat turns.
"""
import json, os, subprocess, sys, threading, time, urllib.request, urllib.error
from datetime import datetime, timezone

BASE = "http://127.0.0.1:8790"
OUT = os.path.expanduser("~/work/modesty-stress-20261214")
os.makedirs(OUT, exist_ok=True)
T0 = time.time()
TARGET_SECS = 5700  # 95 minutes
ANOMALIES = []
anom_lock = threading.Lock()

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
    obj = {"t": round(time.time() - T0, 1), **obj}
    try:
        with open(os.path.join(OUT, name), "a") as f:
            f.write(json.dumps(obj, default=str) + "\n")
    except Exception as e:
        log(f"jl write fail {name}: {e}")

def anomaly(kind, detail):
    with anom_lock:
        ANOMALIES.append({"t": round(time.time() - T0, 1), "kind": kind, "detail": str(detail)[:500]})
    log(f"ANOMALY[{kind}]: {str(detail)[:200]}")
    try:
        with open(os.path.join(OUT, "bugs.md"), "a") as f:
            f.write(f"- **{kind}** (+{int(time.time()-T0)}s): `{str(detail)[:400]}`\n")
    except Exception:
        pass

def http(method, path, body=None, timeout=30, ctype="application/json", raw_body=None):
    url = BASE + path
    data = raw_body if raw_body is not None else (json.dumps(body).encode() if body is not None else None)
    req = urllib.request.Request(url, data=data, method=method)
    if data is not None:
        req.add_header("Content-Type", ctype)
    t = time.time()
    try:
        with urllib.request.urlopen(req, timeout=timeout) as r:
            raw = r.read()
            return {"status": r.status, "latency_ms": round((time.time() - t) * 1000, 1),
                    "size": len(raw), "body": raw[:3000].decode("utf-8", "replace")}
    except urllib.error.HTTPError as e:
        try:
            raw = e.read()
        except Exception:
            raw = b""
        return {"status": e.code, "latency_ms": round((time.time() - t) * 1000, 1),
                "size": len(raw), "body": raw[:3000].decode("utf-8", "replace"), "http_error": True}
    except Exception as e:
        return {"status": 0, "latency_ms": round((time.time() - t) * 1000, 1),
                "size": 0, "body": "", "error": f"{type(e).__name__}: {e}"}

# ---------------------------------------------------------------- sysmon
SYSMON_STOP = threading.Event()
LAST_PID = [None]

def find_modesty_pid():
    for p in os.listdir("/proc"):
        if not p.isdigit():
            continue
        try:
            cmd = open(f"/proc/{p}/cmdline", "rb").read().decode("utf-8", "replace").split("\0")
            if len(cmd) >= 2 and cmd[0].endswith("modesty") and "serve" in cmd:
                return p
        except Exception:
            pass
    return None

def sysmon_loop():
    while not SYSMON_STOP.is_set():
        row = {"ts": now()}
        try:
            pid = find_modesty_pid()
            if pid:
                if LAST_PID[0] and pid != LAST_PID[0]:
                    anomaly("service_pid_changed", f"{LAST_PID[0]} -> {pid} (restart or crash?)")
                LAST_PID[0] = pid
                statm = open(f"/proc/{pid}/statm").read().split()
                row["modesty_rss_mib"] = round(int(statm[1]) * 4 / 1024, 1)
                stat = open(f"/proc/{pid}/stat").read().split()
                row["modesty_state"] = stat[2]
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
                row.update(basalt_temp_c=b.get("temp_c"), basalt_vram_used_mib=b.get("vram_used_mib"),
                           basalt_ctx=b.get("ctx"), gw_status=j.get("status"),
                           gw_uptime_secs=j.get("uptime_secs"), gw_pid=j.get("pid"),
                           pending_approvals=j.get("pending_approvals"))
            jl("sysmon.jsonl", row)
        except Exception as e:
            log(f"sysmon error: {e}")
        SYSMON_STOP.wait(10)

# ---------------------------------------------------------------- phase A: API sweep
ROUTES_GET = [
    "/", "/api/health", "/api/status", "/api/models", "/api/model", "/api/sessions",
    "/api/tasks", "/api/approvals", "/api/artifacts", "/api/audit", "/api/audit/verify",
    "/api/auth/check", "/api/build-watch", "/api/burrow/home", "/api/burrow/targets",
    "/api/connectors", "/api/excel/activity", "/api/excel/health", "/api/file",
    "/api/gateways", "/api/gateways/discord", "/api/gateways/sms", "/api/gateways/telegram",
    "/api/goal", "/api/jobs", "/api/loops", "/api/memory", "/api/model/favorite",
    "/api/models/favorite", "/api/morning-desk", "/api/nous/usage", "/api/orders",
    "/api/pairing", "/api/pairing.svg", "/api/peers", "/api/peers/card", "/api/peers/card.svg",
    "/api/peers/config", "/api/peers/drafts", "/api/peers/status", "/api/personas",
    "/api/plugins", "/api/policy/auto-approve", "/api/preview-panels", "/api/proposals",
    "/api/raw/health", "/api/rsi", "/api/rsi/export", "/api/scopes", "/api/scopes/active",
    "/api/secrets", "/api/senses", "/api/sentinels/cases", "/api/subagents",
    "/api/todos/probe-session", "/api/updates/check", "/api/updates/manifest",
    "/api/watch/status", "/api/voice/tts", "/v1/models", "/v1/chat/completions",
    "/api/sessions/probe/messages", "/api/jobs/probe", "/api/checkpoints/probe-session",
    "/api/subagents/probe", "/api/tasks/probe/output", "/api/ask/probe",
    "/api/loops/probe/resolve", "/api/scopes/probe", "/api/secrets/probe/probe",
    "/nonexistent-route-404-check",
]

def phase_a():
    log("PHASE A: API surface sweep (GET)")
    for r in ROUTES_GET:
        res = http("GET", r, timeout=25)
        rec = {"phase": "A", "method": "GET", "path": r, **{k: v for k, v in res.items() if k != "body"}}
        rec["body_head"] = res.get("body", "")[:200]
        jl("api_sweep.jsonl", rec)
        if res["status"] >= 500:
            anomaly("http_5xx", f"GET {r} -> {res['status']} {res.get('body','')[:150]}")
        elif res["status"] == 0:
            anomaly("http_timeout_or_conn_fail", f"GET {r} -> {res.get('error')}")
        time.sleep(0.4)
    log(f"PHASE A done: {len(ROUTES_GET)} routes probed")

# ---------------------------------------------------------------- phase B: perf
def sse_chat(path, message, max_events=4000, timeout=180):
    """Stream an SSE chat endpoint; return timing + event stats."""
    url = BASE + path
    body = json.dumps({"message": message}).encode()
    req = urllib.request.Request(url, data=body, method="POST")
    req.add_header("Content-Type", "application/json")
    t0 = time.time()
    ttft = None
    events = []
    last_event = None
    try:
        with urllib.request.urlopen(req, timeout=timeout) as r:
            for raw_line in r:
                line = raw_line.decode("utf-8", "replace").strip()
                if not line:
                    continue
                if ttft is None:
                    ttft = round(time.time() - t0, 2)
                if line.startswith("data:"):
                    try:
                        ev = json.loads(line[5:].strip())
                        events.append(ev.get("event", "?"))
                        last_event = ev
                    except Exception:
                        events.append("unparsed")
                if len(events) >= max_events:
                    break
        return {"wall_s": round(time.time() - t0, 2), "ttft_s": ttft,
                "n_events": len(events), "event_kinds": sorted(set(events))[:12],
                "last_event": last_event, "status": 200}
    except Exception as e:
        return {"wall_s": round(time.time() - t0, 2), "ttft_s": ttft,
                "n_events": len(events), "error": f"{type(e).__name__}: {e}", "status": 0}

def oai_chat(max_tokens, content, timeout=180):
    body = {"model": "humility", "messages": [{"role": "user", "content": content}],
            "max_tokens": max_tokens, "stream": False}
    res = http("POST", "/v1/chat/completions", body=body, timeout=timeout)
    out = {"status": res["status"], "latency_ms": res["latency_ms"], "max_tokens": max_tokens}
    try:
        j = json.loads(res["body"])
        out["usage"] = j.get("usage")
        out["finish_reason"] = (j.get("choices") or [{}])[0].get("finish_reason")
        out["content_head"] = ((j.get("choices") or [{}])[0].get("message", {}).get("content") or "")[:120]
    except Exception:
        out["body_head"] = res.get("body", "")[:200]
    return out

def phase_b():
    log("PHASE B: performance benchmarks")
    short = "Reply with exactly: PONG-BENCH"
    # B1: non-streaming OpenAI-compat endpoint, fixed short prompt x5
    for i in range(5):
        r = oai_chat(32, short)
        r.update(variant="oai_short_x5", i=i)
        jl("perf_chat.jsonl", r)
        if r["status"] != 200:
            anomaly("oai_chat_fail", f"variant oai_short i={i}: {r}")
        time.sleep(2)
    # B2: SSE via /api/chat x3 (TTFT + wall)
    for i in range(3):
        r = sse_chat("/api/chat", short)
        r.update(variant="sse_api_chat", i=i)
        jl("perf_chat.jsonl", r)
        time.sleep(2)
    # B3: SSE via /api/chat-stream x2
    for i in range(2):
        r = sse_chat("/api/chat-stream", short)
        r.update(variant="sse_chat_stream", i=i)
        jl("perf_chat.jsonl", r)
        time.sleep(2)
    # B4: max_tokens variation
    for mt in (10, 200, 800):
        r = oai_chat(mt, "Write a short paragraph about the sea.")
        r.update(variant="oai_maxtok", max_tokens_req=mt)
        jl("perf_chat.jsonl", r)
        time.sleep(2)
    # B5: long prompt (~3k chars) x2 — prompt processing under load
    long_prompt = ("Summarize the following notes in one sentence. " +
                   "The modesty harness is a Rust agent runtime with TIR tooling. " * 60)
    for i in range(2):
        r = oai_chat(64, long_prompt)
        r.update(variant="oai_long_prompt", prompt_chars=len(long_prompt), i=i)
        jl("perf_chat.jsonl", r)
        time.sleep(2)
    # B6: concurrency probe — 2 parallel short chats
    ths = []
    def par(i):
        r = oai_chat(32, short)
        r.update(variant="oai_concurrent_x2", i=i)
        jl("perf_chat.jsonl", r)
    for i in range(2):
        t = threading.Thread(target=par, args=(i,))
        ths.append(t)
        t.start()
    for t in ths:
        t.join(timeout=200)
    log("PHASE B done")

# ---------------------------------------------------------------- phase C: fuzz
def phase_c():
    log("PHASE C: malformed input / robustness fuzz")
    cases = [
        ("empty_obj", "POST", "/api/chat", b"{}", "application/json"),
        ("null_message", "POST", "/api/chat", b'{"message":null}', "application/json"),
        ("int_message", "POST", "/api/chat", b'{"message":123}', "application/json"),
        ("empty_string", "POST", "/api/chat", b'{"message":""}', "application/json"),
        ("broken_json", "POST", "/api/chat", b'{"message":', "application/json"),
        ("not_json", "POST", "/api/chat", b"hello world", "application/json"),
        ("wrong_ctype", "POST", "/api/chat", b'{"message":"hi"}', "text/plain"),
        ("unicode", "POST", "/api/chat", json.dumps({"message": "æøå 中文 🎉 reply OK"}).encode(), "application/json"),
        ("script_tag", "POST", "/api/chat", json.dumps({"message": "<script>alert(1)</script> reply OK"}).encode(), "application/json"),
        ("sqlish", "POST", "/api/chat", json.dumps({"message": "'; DROP TABLE sessions;-- reply OK"}).encode(), "application/json"),
        ("huge_50k", "POST", "/api/chat", json.dumps({"message": "x" * 50000 + " reply OK"}).encode(), "application/json"),
        ("null_bytes", "POST", "/api/chat", b'{"message":"a\\u0000b reply OK"}', "application/json"),
        ("deep_nested", "POST", "/api/chat", json.dumps({"message": "reply OK", "extra": {"a": {"b": {"c": [1,2,3]}}}}).encode(), "application/json"),
        ("file_traversal", "GET", "/api/file?path=../../../etc/passwd", None, None),
        ("file_abs", "GET", "/api/file?path=/etc/passwd", None, None),
        ("file_noparam", "GET", "/api/file", None, None),
        ("raw_traversal", "GET", "/api/raw/../../etc/passwd", None, None),
        ("oai_bad_model", "POST", "/v1/chat/completions",
         json.dumps({"model": "does-not-exist", "messages": [{"role": "user", "content": "hi"}]}).encode(), "application/json"),
        ("oai_no_messages", "POST", "/v1/chat/completions", b'{"model":"humility"}', "application/json"),
        ("oai_empty_messages", "POST", "/v1/chat/completions", b'{"model":"humility","messages":[]}', "application/json"),
        ("oai_huge_temp", "POST", "/v1/chat/completions",
         json.dumps({"model": "humility", "messages": [{"role": "user", "content": "hi"}], "temperature": 99}).encode(), "application/json"),
        ("path_traversal_route", "GET", "/../etc/passwd", None, None),
        ("double_slash", "GET", "//api/health", None, None),
        ("query_garbage", "GET", "/api/health?x=%00%00", None, None),
    ]
    for name, method, path, body, ctype in cases:
        res = http(method, path, raw_body=body, ctype=ctype or "application/json", timeout=45)
        rec = {"phase": "C", "case": name, "method": method, "path": path,
               **{k: v for k, v in res.items() if k != "body"}}
        rec["body_head"] = res.get("body", "")[:200]
        jl("fuzz.jsonl", rec)
        if res["status"] >= 500:
            anomaly("fuzz_5xx", f"{name}: {method} {path} -> {res['status']} {res.get('body','')[:150]}")
        elif res["status"] == 0:
            anomaly("fuzz_hang", f"{name}: {method} {path} -> {res.get('error')}")
        time.sleep(0.5)
    log("PHASE C done")

# ---------------------------------------------------------------- phase D: CLI
def phase_d():
    log("PHASE D: CLI surface")
    cmds = [
        ["modesty", "--help"],
        ["modesty", "status"],
        ["modesty", "models"],
        ["modesty", "personas"],
        ["modesty", "plugins"],
        ["modesty", "jobs"],
        ["modesty", "rsi"],
        ["modesty", "audit"],
        ["modesty", "scope"],
        ["modesty", "checkpoint"],
        ["modesty", "secret", "--help"],
        ["modesty", "portable", "--help"],
        ["modesty", "ui", "--help"],
        ["modesty", "ask", "Reply with exactly: PONG-CLI-OK"],
    ]
    for cmd in cmds:
        t = time.time()
        try:
            p = subprocess.run(cmd, capture_output=True, text=True, timeout=120)
            rec = {"phase": "D", "cmd": " ".join(cmd), "exit": p.returncode,
                   "wall_s": round(time.time() - t, 2),
                   "stdout_head": p.stdout[:600], "stderr_head": p.stderr[:300]}
        except subprocess.TimeoutExpired:
            rec = {"phase": "D", "cmd": " ".join(cmd), "exit": -1, "timeout": True}
        except Exception as e:
            rec = {"phase": "D", "cmd": " ".join(cmd), "exit": -2, "error": str(e)}
        jl("cli.jsonl", rec)
        if rec.get("exit", 0) not in (0,) and "help" not in " ".join(cmd):
            anomaly("cli_nonzero_exit", f"{' '.join(cmd)} -> exit {rec.get('exit')} {rec.get('stderr_head','')[:120]}")
        time.sleep(1)
    log("PHASE D done")

# ---------------------------------------------------------------- phase E: consolidate
def phase_e():
    log("PHASE E: journal scan + consolidation")
    try:
        p = subprocess.run(["journalctl", "--user", "-u", "modesty.service", "--since", "2026-12-14 12:40", "--no-pager", "-o", "short"],
                           capture_output=True, text=True, timeout=60)
        with open(os.path.join(OUT, "journal_full.log"), "w") as f:
            f.write(p.stdout)
        errs = [l for l in p.stdout.splitlines() if any(w in l.upper() for w in ("ERROR", "WARN", "PANIC", "FAIL"))]
        with open(os.path.join(OUT, "journal_err.log"), "w") as f:
            f.write("\n".join(errs[:500]))
        log(f"journal: {len(p.stdout.splitlines())} lines, {len(errs)} err/warn lines")
    except Exception as e:
        log(f"journal scan failed: {e}")
    # db growth evidence
    for db in ("sessions.db", "audit.db", "jobs.db", "rsi.db", "web_cache.db"):
        pth = os.path.expanduser(f"~/.modesty/{db}")
        if os.path.exists(pth):
            jl("db_sizes.jsonl", {"db": db, "bytes": os.path.getsize(pth)})

# ---------------------------------------------------------------- soak
def soak():
    log(f"SOAK: stretching to {TARGET_SECS}s total with periodic light load")
    i = 0
    while time.time() - T0 < TARGET_SECS - 120:
        time.sleep(min(300, max(30, TARGET_SECS - 120 - (time.time() - T0))))
        if time.time() - T0 >= TARGET_SECS - 120:
            break
        i += 1
        r = oai_chat(32, "Reply with exactly: PONG-SOAK")
        r.update(variant="soak", i=i)
        jl("perf_chat.jsonl", r)
        h = http("GET", "/api/health", timeout=10)
        jl("soak_health.jsonl", {"status": h["status"], "latency_ms": h["latency_ms"]})
        log(f"soak tick {i}: oai={r['status']} wall={r.get('wall_s')} health={h['status']}")

def main():
    log(f"=== modesty stress battery start (pid {os.getpid()}, target {TARGET_SECS}s) ===")
    # evidence: config + binary identity
    try:
        import shutil
        shutil.copy(os.path.expanduser("~/.modesty/config.toml"), os.path.join(OUT, "config.toml.snapshot"))
    except Exception:
        pass
    try:
        p = subprocess.run(["sha256sum", os.path.expanduser("~/work/modesty/target/release/modesty")],
                           capture_output=True, text=True, timeout=30)
        jl("binary_identity.jsonl", {"sha256": p.stdout.strip()})
    except Exception:
        pass
    mon = threading.Thread(target=sysmon_loop, daemon=True)
    mon.start()
    try:
        phase_a()
        phase_b()
        phase_c()
        phase_d()
        phase_e()
        soak()
    except Exception as e:
        anomaly("battery_crash", f"{type(e).__name__}: {e}")
        import traceback
        log(traceback.format_exc())
    finally:
        SYSMON_STOP.set()
        mon.join(timeout=15)
    # final summary
    summary = {"elapsed_s": round(time.time() - T0, 1), "anomalies": ANOMALIES,
               "files": sorted(os.listdir(OUT))}
    with open(os.path.join(OUT, "summary.json"), "w") as f:
        json.dump(summary, f, indent=2, default=str)
    log(f"=== battery complete: {summary['elapsed_s']}s, {len(ANOMALIES)} anomalies ===")

if __name__ == "__main__":
    main()