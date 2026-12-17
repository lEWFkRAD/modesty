#!/usr/bin/env python3
"""Modesty stress battery v2 — peer-host — 2026-12-15.

Run 2 of the battery. Target build: gitea/main 80f86f7 (deployed 2026-12-15).
Backend: humility via basalt tunnel :18085, model IDLE at start (clean cold-cache numbers).

Improvements over v1 (2026-12-14):
  - build identity (git sha) recorded with every data file
  - response Content-Type captured (verifies F-05)
  - concurrency sweep repeated 3x per N -> distribution of empty-200 counts (F-02 was racy, single sample)
  - max_tokens ladder 10/64/512/2048 with finish_reason + usage (F-09)
  - TTFT measured on short (warm+cold) and long answers (F-03)
  - new API surface swept: sdoc, voice/voices, oneshot, speculate, settings, sites,
    doc-reader, updates/download+publish, connectors/install, etc. (~96 routes total)
  - WAL sizes recorded, then `modesty checkpoint` run, sizes recorded again (F-08)
  - sysmon every 5s with thread/fd/io counters (leak detection, denser than v1)
  - p50/p95/p99 latency percentiles in summary
  - CLI run with full binary path (v1's exit -2 was a PATH papercut, not a bug)
  - fuzz extended to new endpoints + oai stream:true + max_tokens:0 + negative temperature

All data appended to JSONL under ~/work/modesty-stress-20261215/.
Nothing posted anywhere; probes read-only except small chat turns + one checkpoint.
"""
import json, os, subprocess, sys, threading, time, urllib.request, urllib.error
from datetime import datetime, timezone

BASE = "http://127.0.0.1:8790"
BIN = os.path.expanduser("~/work/modesty/target/release/modesty")
OUT = os.path.expanduser("~/work/modesty-stress-20261215")
os.makedirs(OUT, exist_ok=True)
T0 = time.time()
TARGET_SECS = 7200  # 2 hours
ANOMALIES = []
anom_lock = threading.Lock()
LATENCIES = []  # every successful/failed HTTP latency, for percentiles
BUILD_SHA = ["unknown"]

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
    obj = {"t": round(time.time() - T0, 1), "build": BUILD_SHA[0], **obj}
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
            lat = round((time.time() - t) * 1000, 1)
            LATENCIES.append(lat)
            return {"status": r.status, "latency_ms": lat, "size": len(raw),
                    "ctype": r.headers.get("Content-Type", ""),
                    "body": raw[:3000].decode("utf-8", "replace")}
    except urllib.error.HTTPError as e:
        try:
            raw = e.read()
        except Exception:
            raw = b""
        lat = round((time.time() - t) * 1000, 1)
        LATENCIES.append(lat)
        return {"status": e.code, "latency_ms": lat, "size": len(raw),
                "ctype": e.headers.get("Content-Type", "") if e.headers else "",
                "body": raw[:3000].decode("utf-8", "replace"), "http_error": True}
    except Exception as e:
        return {"status": 0, "latency_ms": round((time.time() - t) * 1000, 1), "size": 0,
                "ctype": "", "body": "", "error": f"{type(e).__name__}: {e}"}

def http_stream(path, deadline_s=12, max_bytes=65536):
    """Raw-socket GET with a HARD deadline — for SSE routes that never close.
    urllib's timeout resets on every recv, so a live stream blocks forever."""
    import socket
    t = time.time()
    try:
        s = socket.create_connection(("127.0.0.1", 8790), timeout=5)
        s.sendall((f"GET {path} HTTP/1.1\r\nHost: 127.0.0.1:8790\r\n"
                   f"Accept: text/event-stream\r\nConnection: close\r\n\r\n").encode())
        s.settimeout(deadline_s)
        data = b""
        while len(data) < max_bytes:
            chunk = s.recv(4096)
            if not chunk:
                break
            data += chunk
        s.close()
        head = data[:300].decode("utf-8", "replace")
        status = 0
        if head.startswith("HTTP/"):
            try:
                status = int(head.split()[1])
            except Exception:
                status = 0
        return {"status": status, "latency_ms": round((time.time() - t) * 1000, 1),
                "size": len(data),
                "ctype": "text/event-stream" if b"text/event-stream" in data[:400] else "",
                "body": head, "stream_probe": True}
    except Exception as e:
        return {"status": 0, "latency_ms": round((time.time() - t) * 1000, 1), "size": 0,
                "ctype": "", "body": "", "error": f"{type(e).__name__}: {e}", "stream_probe": True}

# ---------------------------------------------------------------- sysmon (denser: 5s, +threads/fd/io)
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
            continue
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
                try:
                    st = open(f"/proc/{pid}/status").read()
                    for line in st.splitlines():
                        if line.startswith("Threads:"):
                            row["modesty_threads"] = int(line.split()[1])
                        elif line.startswith("FDSize:"):
                            row["modesty_fdsize"] = int(line.split()[1])
                except Exception:
                    pass
                try:
                    io = open(f"/proc/{pid}/io").read()
                    for line in io.splitlines():
                        if line.startswith("read_bytes:"):
                            row["modesty_read_bytes"] = int(line.split()[1])
                        elif line.startswith("write_bytes:"):
                            row["modesty_write_bytes"] = int(line.split()[1])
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
                row.update(basalt_temp_c=b.get("temp_c"), basalt_vram_used_mib=b.get("vram_used_mib"),
                           basalt_ctx=b.get("ctx"), gw_status=j.get("status"),
                           gw_uptime_secs=j.get("uptime_secs"), gw_pid=j.get("pid"),
                           pending_approvals=j.get("pending_approvals"))
            jl("sysmon.jsonl", row)
        except Exception as e:
            log(f"sysmon error: {e}")
        SYSMON_STOP.wait(5)

# ---------------------------------------------------------------- phase 0: identity
def phase_0():
    log("PHASE 0: build identity + config snapshot")
    try:
        import shutil
        shutil.copy(os.path.expanduser("~/.modesty/config.toml"), os.path.join(OUT, "config.toml.snapshot"))
    except Exception:
        pass
    try:
        p = subprocess.run(["sha256sum", BIN], capture_output=True, text=True, timeout=30)
        jl("binary_identity.jsonl", {"sha256": p.stdout.strip()})
    except Exception:
        pass
    h = http("GET", "/api/health", timeout=10)
    if h["status"] == 200:
        try:
            j = json.loads(h["body"])
            BUILD_SHA[0] = j.get("build_git_sha", "unknown")
            jl("build_identity.jsonl", {"build_git_sha": j.get("build_git_sha"),
                                        "build_commit_at": j.get("build_commit_at"),
                                        "git_rev": j.get("git_rev"),
                                        "harness_mode": j.get("harness_mode"),
                                        "gw_status": j.get("status"),
                                        "basalt": j.get("basalt"),
                                        "hindsight_healthy": (j.get("hindsight") or {}).get("healthy")})
            log(f"build_git_sha={BUILD_SHA[0]} gw_status={j.get('status')} hindsight_healthy={(j.get('hindsight') or {}).get('healthy')}")
        except Exception as e:
            log(f"health parse fail: {e}")
    else:
        anomaly("health_fail_at_start", f"GET /api/health -> {h['status']} {h.get('error','')}")

# ---------------------------------------------------------------- phase A: API sweep (old + new surface)
ROUTES_GET = [
    # --- v1 routes (comparability) ---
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
    # --- new surface in 80f86f7 (structdoc v0.3, voice, proactivity, self-updater, sites) ---
    "/api/sdoc", "/api/sdoc/digest", "/api/sdoc/query", "/api/sdoc/render",
    "/api/voice/voices", "/api/voice/stt", "/api/oneshot", "/api/speculate",
    "/api/settings", "/api/sites", "/api/doc-reader/status",
    "/api/watch/tick", "/api/sentinels/stream", "/api/push/register",
    "/api/webhook/sentinel", "/api/updates/download", "/api/updates/publish",
    "/v1/updates/manifest", "/api/connectors/install", "/api/connectors/reload-all",
    "/api/connectors/oauth/start", "/api/connectors/github/import-gh",
    "/api/burrow/jump", "/api/orders/init", "/api/rsi/feedback",
    "/api/excel/cancel", "/api/excel/ingest", "/api/peers/add",
    "/api/subagents/spawn", "/api/auth/login", "/api/auth/logout",
    "/api/sms/twilio", "/api/build-watch-start",
]

def phase_a():
    log(f"PHASE A: API surface sweep (GET) — {len(ROUTES_GET)} routes")
    # SSE / long-stream routes get a hard-deadline raw-socket probe (urlopen.read() blocks forever on live streams)
    SSE_ROUTES = {"/api/sentinels/stream", "/api/updates/download"}
    for r in ROUTES_GET:
        res = http_stream(r) if r in SSE_ROUTES else http("GET", r, timeout=25)
        rec = {"phase": "A", "method": "GET", "path": r, **{k: v for k, v in res.items() if k != "body"}}
        rec["body_head"] = res.get("body", "")[:200]
        jl("api_sweep.jsonl", rec)
        if res["status"] >= 500:
            anomaly("http_5xx", f"GET {r} -> {res['status']} {res.get('body','')[:150]}")
        elif res["status"] == 0:
            anomaly("http_timeout_or_conn_fail", f"GET {r} -> {res.get('error')}")
        time.sleep(0.4)
    log(f"PHASE A done: {len(ROUTES_GET)} routes probed")

# ---------------------------------------------------------------- phase B: idle perf benchmark
def sse_chat(path, message, max_events=4000, timeout=180):
    """Stream an SSE chat endpoint; return timing + event stats. ttft = first data line, ttft_content = first content-bearing event."""
    url = BASE + path
    body = json.dumps({"message": message}).encode()
    req = urllib.request.Request(url, data=body, method="POST")
    req.add_header("Content-Type", "application/json")
    t0 = time.time()
    ttft_first_line = None
    ttft_content = None
    events = []
    last_event = None
    try:
        with urllib.request.urlopen(req, timeout=timeout) as r:
            for raw_line in r:
                line = raw_line.decode("utf-8", "replace").strip()
                if not line:
                    continue
                if ttft_first_line is None:
                    ttft_first_line = round(time.time() - t0, 2)
                if line.startswith("data:"):
                    try:
                        ev = json.loads(line[5:].strip())
                        events.append(ev.get("event", "?"))
                        last_event = ev
                        if ttft_content is None and ev.get("event") in ("reasoning_delta", "delta", "content_delta", "text_delta", "token"):
                            ttft_content = round(time.time() - t0, 2)
                    except Exception:
                        events.append("unparsed")
                if len(events) >= max_events:
                    break
        return {"wall_s": round(time.time() - t0, 2), "ttft_first_line_s": ttft_first_line,
                "ttft_content_s": ttft_content,
                "n_events": len(events), "event_kinds": sorted(set(events))[:12],
                "last_event": last_event, "status": 200}
    except Exception as e:
        return {"wall_s": round(time.time() - t0, 2), "ttft_first_line_s": ttft_first_line,
                "ttft_content_s": ttft_content,
                "n_events": len(events), "error": f"{type(e).__name__}: {e}", "status": 0}

def oai_chat(max_tokens, content, timeout=180, stream=False, temperature=None):
    body = {"model": "humility", "messages": [{"role": "user", "content": content}],
            "max_tokens": max_tokens, "stream": stream}
    if temperature is not None:
        body["temperature"] = temperature
    res = http("POST", "/v1/chat/completions", body=body, timeout=timeout)
    out = {"status": res["status"], "latency_ms": res["latency_ms"], "max_tokens": max_tokens,
           "stream": stream}
    if temperature is not None:
        out["temperature"] = temperature
    try:
        j = json.loads(res["body"])
        out["usage"] = j.get("usage")
        out["finish_reason"] = (j.get("choices") or [{}])[0].get("finish_reason")
        out["content_head"] = ((j.get("choices") or [{}])[0].get("message", {}).get("content") or "")[:120]
    except Exception:
        out["body_head"] = res.get("body", "")[:200]
    return out

def phase_b():
    log("PHASE B: idle-model performance benchmark (cold -> warm matrix)")
    short = "Reply with exactly: PONG-BENCH-V2"
    # B1: COLD cache — first requests after idle; clean prefill measurement
    for i in range(3):
        r = oai_chat(32, short)
        r.update(variant="oai_cold_x3", i=i)
        jl("perf_chat.jsonl", r)
        if r["status"] != 200:
            anomaly("oai_chat_fail", f"variant oai_cold i={i}: {r}")
        time.sleep(2)
    # B2: WARM cache — same request repeated; measures cached-instruction turn time
    for i in range(5):
        r = oai_chat(32, short)
        r.update(variant="oai_warm_x5", i=i)
        jl("perf_chat.jsonl", r)
        time.sleep(2)
    # B3: max_tokens ladder with finish_reason (F-09 verification)
    for mt in (10, 64, 512, 2048):
        r = oai_chat(mt, "Write a short paragraph about the sea.")
        r.update(variant="oai_maxtok_ladder", max_tokens_req=mt)
        jl("perf_chat.jsonl", r)
        u = r.get("usage") or {}
        ct = u.get("completion_tokens")
        if isinstance(ct, int) and ct > mt * 1.25:
            anomaly("maxtok_overrun", f"max_tokens={mt} -> completion_tokens={ct} (finish_reason={r.get('finish_reason')})")
        time.sleep(2)
    # B4: TTFT streaming — short answer warm (bundling check, F-03)
    for i in range(2):
        r = sse_chat("/api/chat", short)
        r.update(variant="sse_short_warm", i=i)
        jl("perf_chat.jsonl", r)
        time.sleep(2)
    # B4b: same on the dedicated streaming endpoint (v1 probed both)
    for i in range(2):
        r = sse_chat("/api/chat-stream", short)
        r.update(variant="sse_stream_short_warm", i=i)
        jl("perf_chat.jsonl", r)
        time.sleep(2)
    # B5: TTFT streaming — long answer (trickle check, F-03)
    long_prompt = ("Write a detailed 300-word essay about the history of bridges. "
                   "The modesty harness is a Rust agent runtime with TIR tooling. " * 20)
    r = sse_chat("/api/chat", long_prompt, timeout=300)
    r.update(variant="sse_long")
    jl("perf_chat.jsonl", r)
    time.sleep(2)
    # B6: oai-compat streaming (stream:true) — compat-layer streaming check
    r = oai_chat(64, short, stream=True)
    r.update(variant="oai_stream_true")
    jl("perf_chat.jsonl", r)
    time.sleep(2)
    # B7: long prompt prefill x2
    long_prompt2 = ("Summarize the following notes in one sentence. "
                    "The modesty harness is a Rust agent runtime with TIR tooling. " * 60)
    for i in range(2):
        r = oai_chat(64, long_prompt2)
        r.update(variant="oai_long_prompt", prompt_chars=len(long_prompt2), i=i)
        jl("perf_chat.jsonl", r)
        time.sleep(2)
    log("PHASE B done")

# ---------------------------------------------------------------- phase C: fuzz (v1 cases + new-endpoint cases)
def phase_c():
    log("PHASE C: malformed input / robustness fuzz")
    cases = [
        # --- v1 cases (comparability) ---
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
        # --- new cases: new endpoints + oai edge params ---
        ("oai_maxtok_zero", "POST", "/v1/chat/completions",
         json.dumps({"model": "humility", "messages": [{"role": "user", "content": "hi"}], "max_tokens": 0}).encode(), "application/json"),
        ("oai_negative_temp", "POST", "/v1/chat/completions",
         json.dumps({"model": "humility", "messages": [{"role": "user", "content": "hi"}], "temperature": -1}).encode(), "application/json"),
        ("oai_stream_true_bad", "POST", "/v1/chat/completions",
         json.dumps({"model": "humility", "messages": [{"role": "user", "content": "Reply OK"}], "stream": True}).encode(), "application/json"),
        ("sdoc_query_bad", "POST", "/api/sdoc/query", b'{"q":', "application/json"),
        ("sdoc_query_empty", "POST", "/api/sdoc/query", b'{}', "application/json"),
        ("oneshot_empty", "POST", "/api/oneshot", b'{}', "application/json"),
        ("voice_tts_bad", "POST", "/api/voice/tts", b'{}', "application/json"),
        ("speculate_bad", "POST", "/api/speculate", b'{}', "application/json"),
        ("settings_bad", "POST", "/api/settings", b'{"not_a_key":', "application/json"),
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

# ---------------------------------------------------------------- phase D: CLI (full path — v1's exit -2 was PATH)
def phase_d():
    log("PHASE D: CLI surface (full binary path)")
    cmds = [
        [BIN, "--version"],
        [BIN, "--help"],
        [BIN, "status"],
        [BIN, "models"],
        [BIN, "personas"],
        [BIN, "plugins"],
        [BIN, "jobs"],
        [BIN, "rsi"],
        [BIN, "audit"],
        [BIN, "scope"],
        [BIN, "secret", "--help"],
        [BIN, "portable", "--help"],
        [BIN, "ui", "--help"],
        [BIN, "update", "--help"],
        [BIN, "ask", "Reply with exactly: PONG-CLI-V2"],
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
        if rec.get("exit", 0) not in (0,) and "--help" not in " ".join(cmd):
            anomaly("cli_nonzero_exit", f"{' '.join(cmd)} -> exit {rec.get('exit')} {rec.get('stderr_head','')[:120]}")
        time.sleep(1)
    log("PHASE D done")

# ---------------------------------------------------------------- phase E: WAL + checkpoint (F-08)
def db_sizes(tag):
    sizes = {}
    d = os.path.expanduser("~/.modesty")
    try:
        for f in sorted(os.listdir(d)):
            if f.endswith(".db") or f.endswith("-wal") or f.endswith("-shm"):
                pth = os.path.join(d, f)
                if os.path.isfile(pth):
                    sizes[f] = os.path.getsize(pth)
    except Exception as e:
        sizes["error"] = str(e)
    jl("db_sizes.jsonl", {"tag": tag, "sizes": sizes})
    return sizes

def phase_e():
    log("PHASE E: WAL sizes -> checkpoint -> WAL sizes (F-08 verification)")
    before = db_sizes("before_checkpoint")
    try:
        p = subprocess.run([BIN, "checkpoint"], capture_output=True, text=True, timeout=120)
        jl("checkpoint_run.jsonl", {"exit": p.returncode, "stdout_head": p.stdout[:400], "stderr_head": p.stderr[:300]})
        log(f"checkpoint exit={p.returncode} {p.stdout[:120]}")
    except Exception as e:
        jl("checkpoint_run.jsonl", {"error": str(e)[:200]})
        log(f"checkpoint failed: {e}")
    after = db_sizes("after_checkpoint")
    # journal scan
    try:
        p = subprocess.run(["journalctl", "--user", "-u", "modesty.service", "--since", "2026-12-15 15:50", "--no-pager", "-o", "short"],
                           capture_output=True, text=True, timeout=60)
        with open(os.path.join(OUT, "journal_full.log"), "w") as f:
            f.write(p.stdout)
        errs = [l for l in p.stdout.splitlines() if any(w in l.upper() for w in ("ERROR", "WARN", "PANIC", "FAIL"))]
        with open(os.path.join(OUT, "journal_err.log"), "w") as f:
            f.write("\n".join(errs[:500]))
        log(f"journal: {len(p.stdout.splitlines())} lines, {len(errs)} err/warn lines")
    except Exception as e:
        log(f"journal scan failed: {e}")

# ---------------------------------------------------------------- phase F: concurrency distribution (F-02, 3 trials per N)
def phase_f():
    log("PHASE F: concurrency sweep — 3 trials per N (empty-200 distribution)")
    results = []
    for n in (2, 4, 6, 8):
        for trial in range(3):
            lat = []
            served = [0]
            empty200 = [0]
            errs = [0]
            def par(i):
                r = oai_chat(32, "Reply with exactly: PONG-CONC")
                lat.append(r["latency_ms"])
                if r["status"] == 200:
                    content = (r.get("content_head") or "").strip()
                    # content_head is truncated preview; empty detection via usage if present
                    u = r.get("usage") or {}
                    ct = u.get("completion_tokens")
                    if ct == 0 or (ct is None and not content):
                        empty200[0] += 1
                    else:
                        served[0] += 1
                else:
                    errs[0] += 1
                jl("conc_trial.jsonl", {"N": n, "trial": trial, "i": i, "status": r["status"],
                                         "latency_ms": r["latency_ms"], "usage": r.get("usage"),
                                         "finish_reason": r.get("finish_reason")})
            t0 = time.time()
            ths = [threading.Thread(target=par, args=(i,)) for i in range(n)]
            for t in ths:
                t.start()
            for t in ths:
                t.join(timeout=200)
            wall = round(time.time() - t0, 1)
            row = {"N": n, "trial": trial, "served": served[0], "empty200": empty200[0],
                   "errs": errs[0], "wall_s": wall, "lat_ms": sorted(lat)}
            results.append(row)
            jl("conc_sweep.jsonl", row)
            log(f"conc N={n} trial={trial}: served={served[0]} empty200={empty200[0]} errs={errs[0]} wall={wall}s")
            time.sleep(3)
    # aggregate
    agg = {}
    for n in (2, 4, 6, 8):
        rows = [r for r in results if r["N"] == n]
        agg[n] = {"empty200_counts": [r["empty200"] for r in rows],
                  "served_counts": [r["served"] for r in rows],
                  "wall_s": [r["wall_s"] for r in rows]}
    jl("conc_sweep_aggregate.jsonl", agg)
    log(f"PHASE F done: aggregate {json.dumps(agg)}")

# ---------------------------------------------------------------- phase G: approval pipeline (approve + deny)
def phase_g():
    log("PHASE G: approval pipeline — approve then deny")
    def post(path, body):
        req = urllib.request.Request(BASE + path, data=json.dumps(body).encode(),
                                     headers={"Content-Type": "application/json"})
        return urllib.request.urlopen(req, timeout=180).read().decode()
    def get(path):
        return urllib.request.urlopen(BASE + path, timeout=30).read().decode()
    for approve in (True, False):
        tag = "approve" if approve else "deny"
        cmd = "hello-from-modesty-v2" if approve else "SHOULD-NOT-RUN-V2"
        chat_result = {}
        def chat():
            t0 = time.time()
            try:
                out = post("/api/chat", {"message": f"Use the terminal/exec tool to run this exact command: echo {cmd}. Then reply with the command output."})
                chat_result["out"] = out[-1200:]
                chat_result["wall_s"] = round(time.time() - t0, 1)
            except Exception as e:
                chat_result["err"] = str(e)[:200]
                chat_result["wall_s"] = round(time.time() - t0, 1)
        th = threading.Thread(target=chat)
        th.start()
        decided = None
        for i in range(24):
            time.sleep(2.5)
            try:
                ap = json.loads(get("/api/approvals"))
            except Exception as e:
                ap = {"err": str(e)[:100]}
            items = ap if isinstance(ap, list) else ap.get("approvals", ap.get("items", []))
            pending = [a for a in items if isinstance(a, dict) and not a.get("resolved", a.get("decided", False))]
            if pending:
                a = pending[0]
                aid = a.get("id")
                try:
                    r = post(f"/api/approvals/{aid}/decide", {"approve": approve})
                    decided = {"id": aid, "decide_response": r[:200]}
                    log(f"[{tag}] decided approve={approve} -> {r[:150]}")
                except Exception as e:
                    decided = {"id": aid, "err": str(e)[:200]}
                break
            if not th.is_alive() and i > 3:
                break
        th.join(timeout=5)
        jl("approval_test.jsonl", {"tag": tag, "approve": approve, "decided": decided,
                                    "chat_result": chat_result})
        # audit trail check
        try:
            aud = get("/api/audit")
            jl("approval_audit.jsonl", {"tag": tag, "audit_head": aud[:600]})
        except Exception as e:
            jl("approval_audit.jsonl", {"tag": tag, "err": str(e)[:100]})
        time.sleep(2)
    log("PHASE G done")

# ---------------------------------------------------------------- soak
def soak():
    log(f"SOAK: stretching to {TARGET_SECS}s total with periodic light load")
    i = 0
    while time.time() - T0 < TARGET_SECS - 120:
        time.sleep(min(300, max(30, TARGET_SECS - 120 - (time.time() - T0))))
        if time.time() - T0 >= TARGET_SECS - 120:
            break
        i += 1
        r = oai_chat(32, "Reply with exactly: PONG-SOAK-V2")
        r.update(variant="soak", i=i)
        jl("perf_chat.jsonl", r)
        h = http("GET", "/api/health", timeout=10)
        jl("soak_health.jsonl", {"status": h["status"], "latency_ms": h["latency_ms"]})
        log(f"soak tick {i}: oai={r['status']} wall={r.get('latency_ms')}ms health={h['status']}")

def pctl(data, p):
    if not data:
        return None
    s = sorted(data)
    k = max(0, min(len(s) - 1, int(round((p / 100) * (len(s) - 1)))))
    return s[k]

def main():
    log(f"=== modesty stress battery v2 start (pid {os.getpid()}, target {TARGET_SECS}s) ===")
    mon = threading.Thread(target=sysmon_loop, daemon=True)
    mon.start()
    try:
        phase_0()
        phase_a()
        phase_b()
        phase_c()
        phase_d()
        phase_e()
        phase_f()
        phase_g()
        soak()
    except Exception as e:
        anomaly("battery_crash", f"{type(e).__name__}: {e}")
        import traceback
        log(traceback.format_exc())
    finally:
        SYSMON_STOP.set()
        mon.join(timeout=15)
    summary = {"elapsed_s": round(time.time() - T0, 1), "build_git_sha": BUILD_SHA[0],
               "anomalies": ANOMALIES,
               "latency_p50_ms": pctl(LATENCIES, 50), "latency_p95_ms": pctl(LATENCIES, 95),
               "latency_p99_ms": pctl(LATENCIES, 99), "latency_n": len(LATENCIES),
               "files": sorted(os.listdir(OUT))}
    with open(os.path.join(OUT, "summary.json"), "w") as f:
        json.dump(summary, f, indent=2, default=str)
    log(f"=== battery v2 complete: {summary['elapsed_s']}s, {len(ANOMALIES)} anomalies, p50={summary['latency_p50_ms']}ms p95={summary['latency_p95_ms']}ms p99={summary['latency_p99_ms']}ms ===")

if __name__ == "__main__":
    main()