#!/usr/bin/env python3
"""Approval-loop test: send a tool-using chat, watch /api/approvals, decide if one appears."""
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
        out = post("/api/chat", {"message": "Use the terminal/exec tool to run this exact command: echo hello-from-modesty. Then reply with the command output."})
        chat_result["out"] = out[-1500:]
        chat_result["wall_s"] = round(time.time() - t0, 1)
    except Exception as e:
        chat_result["err"] = str(e)[:200]
        chat_result["wall_s"] = round(time.time() - t0, 1)

th = threading.Thread(target=chat)
th.start()

approved = None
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
        print(f"[+{(i+1)*2.5:.0f}s] PENDING APPROVAL: {json.dumps(a)[:300]}")
        try:
            r = post(f"/api/approvals/{aid}/decide", {"approve": True})
            approved = {"id": aid, "decide_response": r[:200]}
            print(f"[+{(i+1)*2.5:.0f}s] DECIDED approve=True -> {r[:200]}")
        except Exception as e:
            approved = {"id": aid, "err": str(e)[:200]}
            print(f"[+{(i+1)*2.5:.0f}s] DECIDE FAILED: {e}")
        break
    if not th.is_alive() and i > 3:
        break

th.join(timeout=5)
print("CHAT RESULT:", json.dumps(chat_result)[:800])
print("APPROVAL:", json.dumps(approved)[:400] if approved else "none-seen")
# final approvals state
try:
    print("FINAL APPROVALS:", get("/api/approvals")[:400])
except Exception as e:
    print("FINAL APPROVALS ERR:", str(e)[:100])