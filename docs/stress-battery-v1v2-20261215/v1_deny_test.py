#!/usr/bin/env python3
"""Deny-path test: tool-using chat -> pending approval -> decide approve=false -> verify command NOT run."""
import json, time, threading, urllib.request

BASE = "http://127.0.0.1:8790"

def post(path, body):
    req = urllib.request.Request(BASE + path, data=json.dumps(body).encode(),
                                 headers={"Content-Type": "application/json"})
    return urllib.request.urlopen(req, timeout=180).read().decode()

def get(path):
    return urllib.request.urlopen(BASE + path, timeout=30).read().decode()

chat_result = {}
def chat():
    t0 = time.time()
    try:
        out = post("/api/chat", {"message": "Use the terminal/exec tool to run: echo SHOULD-NOT-RUN. Then reply done."})
        chat_result["out_tail"] = out[-800:]
        chat_result["wall_s"] = round(time.time() - t0, 1)
    except Exception as e:
        chat_result["err"] = str(e)[:200]

th = threading.Thread(target=chat)
th.start()

denied = None
for i in range(24):
    time.sleep(2.5)
    try:
        ap = json.loads(get("/api/approvals"))
    except Exception:
        continue
    items = ap if isinstance(ap, list) else ap.get("approvals", ap.get("items", []))
    pending = [a for a in items if isinstance(a, dict) and a.get("id") and not a.get("resolved", False)]
    if pending:
        a = pending[0]
        aid = a["id"]
        cmd = (a.get("request") or {}).get("command", "?")
        print(f"[+{(i+1)*2.5:.0f}s] PENDING: {cmd!r}")
        try:
            r = post(f"/api/approvals/{aid}/decide", {"approve": False})
            denied = {"id": aid, "cmd": cmd, "decide_response": r[:300]}
            print(f"[+{(i+1)*2.5:.0f}s] DENIED -> {r[:300]}")
        except Exception as e:
            denied = {"id": aid, "err": str(e)[:200]}
        break

th.join(timeout=10)
print("CHAT TAIL:", chat_result.get("out_tail", chat_result.get("err", ""))[:600])
print("DENIED:", json.dumps(denied)[:400] if denied else "none-seen")
print("FINAL APPROVALS:", get("/api/approvals")[:200])