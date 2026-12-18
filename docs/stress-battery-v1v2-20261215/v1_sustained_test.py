#!/usr/bin/env python3
"""Sustained long-generation test: one long chat, measure wall + decode rate (answers 'is slow wall normal?')."""
import json, time, urllib.request

BASE = "http://127.0.0.1:8790"

def long_chat(max_tokens, prompt):
    body = {"model": "humility", "messages": [{"role": "user", "content": prompt}],
            "max_tokens": max_tokens, "stream": False}
    req = urllib.request.Request(BASE + "/v1/chat/completions", data=json.dumps(body).encode(),
                                 headers={"Content-Type": "application/json"})
    t0 = time.time()
    raw = urllib.request.urlopen(req, timeout=300).read().decode()
    j = json.loads(raw)
    u = j.get("usage") or {}
    ct = u.get("completion_tokens", 0)
    rt = (u.get("completion_tokens_details") or {}).get("reasoning_tokens", 0)
    wall = time.time() - t0
    return {"max_tokens": max_tokens, "wall_s": round(wall, 1), "completion_tokens": ct,
            "reasoning_tokens": rt, "decode_tok_s": round(ct / wall, 1) if wall else None,
            "prompt_tokens": u.get("prompt_tokens"), "cached": (u.get("prompt_tokens_details") or {}).get("cached_tokens")}

out = []
# warm the cache first with a short call, then a long generation
out.append(long_chat(64, "Reply with exactly: PONG-WARM"))
time.sleep(2)
out.append(long_chat(512, "Write a detailed 400-word explanation of how KV-cache prefix reuse works in transformer inference. Be thorough."))
print(json.dumps(out, indent=1))