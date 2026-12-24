#!/usr/bin/env python3
"""Local RTX 4070 CUDA Vision Grounder + 1-Forward-Pass Logprobs Decider (`ghosthand-local-vlm.service`).

Runs a compact quantized GUI-capable VLM (`Qwen/Qwen2.5-VL-3B-Instruct`, NF4 4-bit,
~2.6 GB VRAM) locally on the laptop's RTX 4070 with zero network RTT and a D3cold-safe
idle VRAM reaper (`--idle-unload 300`).

Endpoints on http://127.0.0.1:8014:
  - GET  /health
  - GET  /v1/models
  - POST /v1/chat/completions  (TRUE 1-forward-pass `logprobs: true` when max_tokens=1,
                                plus streaming SSE and multimodal image support!)
  - POST /ground               (Direct visual pixel grounding for `ghosthand_daemon.py`)
  - POST /unload               (Immediate VRAM release for D3cold / gaming)
"""
from __future__ import annotations

import argparse
import base64
import gc
import http.server
import io
import json
import os
import re
import signal
import socketserver
import threading
import time
from typing import Any

import torch
from PIL import Image

DEFAULT_MODEL_ID = os.environ.get("GHOSTHAND_LOCAL_VLM_MODEL", "Qwen/Qwen2.5-VL-3B-Instruct")
_COORD_PAIR_RE = re.compile(r"(-?\d+(?:\.\d+)?)\s*[,;\s]\s*(-?\d+(?:\.\d+)?)")


def _decode_data_url(url: str) -> Image.Image:
    if url.startswith("data:"):
        _, b64 = url.split(",", 1)
        raw = base64.b64decode(b64)
        return Image.open(io.BytesIO(raw)).convert("RGB")
    raise ValueError("only data: base64 image URLs are supported locally")


class LocalVlmEngine:
    def __init__(
        self,
        model_id: str = DEFAULT_MODEL_ID,
        *,
        load_in_4bit: bool = True,
        idle_unload_s: float = 300.0,
        max_image_side: int = 960,
    ) -> None:
        self.model_id = model_id
        self.load_in_4bit = bool(load_in_4bit)
        self.idle_unload_s = max(0.0, float(idle_unload_s))
        self.max_image_side = max(256, int(max_image_side))
        self._lock = threading.Lock()
        self.model: Any = None
        self.processor: Any = None
        self.loaded: bool = False
        self.device_label: str = "unloaded"
        self.last_used_ts: float = 0.0
        self.requests_served: int = 0
        self.last_ms: float = 0.0
        self._stop = threading.Event()
        self._reaper: threading.Thread | None = None

    def start_reaper(self) -> None:
        if self.idle_unload_s <= 0 or self._reaper is not None:
            return
        self._reaper = threading.Thread(target=self._reaper_loop, daemon=True, name="vlm-idle-reaper")
        self._reaper.start()

    def stop(self) -> None:
        self._stop.set()
        self.unload()

    def _reaper_loop(self) -> None:
        while not self._stop.wait(timeout=20.0):
            if self.loaded and self.idle_unload_s > 0 and (time.monotonic() - self.last_used_ts) >= self.idle_unload_s:
                self.unload()

    def unload(self) -> bool:
        with self._lock:
            if not self.loaded and self.model is None:
                return False
            self.model = None
            self.processor = None
            self.loaded = False
            self.device_label = "unloaded"
        gc.collect()
        if torch.cuda.is_available():
            try:
                torch.cuda.empty_cache()
            except Exception:
                pass
        return True

    def _ensure_loaded_locked(self) -> tuple[Any, Any]:
        if self.model is not None and self.processor is not None:
            return self.model, self.processor

        from transformers import AutoModelForImageTextToText, AutoProcessor, BitsAndBytesConfig

        use_cuda = torch.cuda.is_available()
        kwargs: dict[str, Any] = {
            "attn_implementation": "sdpa",
            "low_cpu_mem_usage": True,
        }
        if use_cuda and self.load_in_4bit:
            kwargs["quantization_config"] = BitsAndBytesConfig(
                load_in_4bit=True,
                bnb_4bit_quant_type="nf4",
                bnb_4bit_use_double_quant=True,
                bnb_4bit_compute_dtype=torch.bfloat16,
            )
            kwargs["device_map"] = {"": 0}
            self.device_label = "cuda:0:nf4"
        elif use_cuda:
            kwargs["dtype"] = torch.bfloat16
            kwargs["device_map"] = {"": 0}
            self.device_label = "cuda:0:bf16"
        else:
            kwargs["dtype"] = torch.float32
            self.device_label = "cpu:fp32"

        self.processor = AutoProcessor.from_pretrained(
            self.model_id,
            min_pixels=128 * 28 * 28,
            max_pixels=640 * 28 * 28,
        )
        self.model = AutoModelForImageTextToText.from_pretrained(self.model_id, **kwargs)
        self.model.eval()
        self.loaded = True
        self.last_used_ts = time.monotonic()
        return self.model, self.processor

    def _resize_pil(self, img: Image.Image) -> Image.Image:
        w, h = img.size
        long_edge = max(w, h)
        if long_edge <= self.max_image_side:
            return img
        scale = self.max_image_side / float(long_edge)
        return img.resize((max(28, int(round(w * scale))), max(28, int(round(h * scale)))), Image.Resampling.BILINEAR)

    def _prepare_inputs_locked(self, processor: Any, messages: list[dict[str, Any]]) -> tuple[dict[str, Any], int]:
        hf_msgs: list[dict[str, Any]] = []
        images: list[Image.Image] = []
        for m in messages:
            role = str(m.get("role") or "user")
            content = m.get("content")
            if isinstance(content, str):
                hf_msgs.append({"role": role, "content": [{"type": "text", "text": content}]})
            elif isinstance(content, list):
                parts: list[dict[str, Any]] = []
                for p in content:
                    if not isinstance(p, dict):
                        continue
                    ptype = p.get("type")
                    if ptype == "text":
                        parts.append({"type": "text", "text": str(p.get("text") or "")})
                    elif ptype == "image_url":
                        url = str((p.get("image_url") or {}).get("url") or "")
                        if url:
                            img = self._resize_pil(_decode_data_url(url))
                            images.append(img)
                            parts.append({"type": "image"})
                hf_msgs.append({"role": role, "content": parts})
        prompt_text = processor.apply_chat_template(hf_msgs, tokenize=False, add_generation_prompt=True)
        if images:
            inputs = processor(text=[prompt_text], images=images, padding=True, return_tensors="pt")
        else:
            inputs = processor(text=[prompt_text], padding=True, return_tensors="pt")
        device = next(self.model.parameters()).device
        inputs = {k: (v.to(device) if isinstance(v, torch.Tensor) else v) for k, v in inputs.items()}
        prompt_tokens = int(inputs["input_ids"].shape[-1])
        return inputs, prompt_tokens

    def chat_completion(self, body: dict[str, Any]) -> dict[str, Any]:
        t0 = time.perf_counter()
        messages = body.get("messages") or []
        max_tokens = max(1, min(int(body.get("max_tokens") or 64), 512))
        want_logprobs = bool(body.get("logprobs", False))
        top_k = max(1, min(int(body.get("top_logprobs") or 10), 20))

        with self._lock:
            model, processor = self._ensure_loaded_locked()
            inputs, prompt_tokens = self._prepare_inputs_locked(processor, messages)
            tok = processor.tokenizer

            # FAST PATH: single forward pass for 1-token logprobs decider (NO generate() loop!)
            if max_tokens == 1 and want_logprobs:
                with torch.inference_mode():
                    out = model(**inputs)
                    last_logits = out.logits[0, -1, :].float()
                    log_probs = torch.log_softmax(last_logits, dim=-1)
                    vals, idxs = torch.topk(log_probs, k=top_k)
                top_list = []
                for v, i in zip(vals.tolist(), idxs.tolist()):
                    piece = tok.decode([int(i)], skip_special_tokens=False)
                    top_list.append({"token": piece, "logprob": round(float(v), 6)})
                best_tok = top_list[0]["token"] if top_list else ""
                best_lp = top_list[0]["logprob"] if top_list else 0.0
                self.last_used_ts = time.monotonic()
                self.requests_served += 1
                self.last_ms = round((time.perf_counter() - t0) * 1000.0, 2)
                return {
                    "id": f"local-vlm-{int(time.time()*1000)}",
                    "object": "chat.completion",
                    "created": int(time.time()),
                    "model": self.model_id,
                    "choices": [{
                        "index": 0,
                        "message": {"role": "assistant", "content": best_tok},
                        "finish_reason": "length",
                        "logprobs": {
                            "content": [{
                                "token": best_tok,
                                "logprob": best_lp,
                                "top_logprobs": top_list,
                            }]
                        },
                    }],
                    "usage": {
                        "prompt_tokens": prompt_tokens,
                        "completion_tokens": 1,
                        "total_tokens": prompt_tokens + 1,
                    },
                    "local_ms": self.last_ms,
                }

            # Standard greedy generation (vision or text)
            with torch.inference_mode():
                gen = model.generate(
                    **inputs,
                    max_new_tokens=max_tokens,
                    do_sample=False,
                    use_cache=True,
                )
            new_ids = gen[0][prompt_tokens:]
            text = tok.decode(new_ids, skip_special_tokens=True).strip()
            comp_tokens = int(new_ids.shape[0])
            self.last_used_ts = time.monotonic()
            self.requests_served += 1
            self.last_ms = round((time.perf_counter() - t0) * 1000.0, 2)
            return {
                "id": f"local-vlm-{int(time.time()*1000)}",
                "object": "chat.completion",
                "created": int(time.time()),
                "model": self.model_id,
                "choices": [{
                    "index": 0,
                    "message": {"role": "assistant", "content": text},
                    "finish_reason": "stop",
                }],
                "usage": {
                    "prompt_tokens": prompt_tokens,
                    "completion_tokens": comp_tokens,
                    "total_tokens": prompt_tokens + comp_tokens,
                },
                "local_ms": self.last_ms,
            }

    def ground_click(self, image_b64: str, instruction: str, orig_w: int, orig_h: int) -> dict[str, Any]:
        """Direct local RTX 4070 visual click grounding -> (x, y) in original display coordinates."""
        t0 = time.perf_counter()
        raw = base64.b64decode(image_b64)
        img = Image.open(io.BytesIO(raw)).convert("RGB")
        resized = self._resize_pil(img)
        rw, rh = resized.size
        buf = io.BytesIO()
        resized.save(buf, format="JPEG", quality=80)
        b64_resized = base64.b64encode(buf.getvalue()).decode("ascii")
        prompt = (
            f"Locate the exact UI target for: {instruction.strip()}\n"
            f"The image size is {rw}x{rh} pixels.\n"
            "Reply with ONLY two integers `x y` for the center pixel of the target."
        )
        res = self.chat_completion({
            "messages": [{
                "role": "user",
                "content": [
                    {"type": "image_url", "image_url": {"url": f"data:image/jpeg;base64,{b64_resized}"}},
                    {"type": "text", "text": prompt},
                ],
            }],
            "max_tokens": 18,
            "temperature": 0.0,
        })
        txt = str((((res.get("choices") or [{}])[0].get("message") or {}).get("content")) or "")
        m = _COORD_PAIR_RE.search(txt)
        if not m:
            raise ValueError(f"could not parse coordinates from model output: {txt!r}")
        rx, ry = float(m.group(1)), float(m.group(2))
        # Handle both pixel space (0..rw, 0..rh) and normalized (0..1) outputs gracefully
        if 0.0 <= rx <= 1.0 and 0.0 <= ry <= 1.0:
            tx = int(round(rx * orig_w))
            ty = int(round(ry * orig_h))
        else:
            tx = int(round(rx * (float(orig_w) / float(max(1, rw)))))
            ty = int(round(ry * (float(orig_h) / float(max(1, rh)))))
        tx = max(0, min(orig_w - 1, tx))
        ty = max(0, min(orig_h - 1, ty))
        return {
            "ok": True,
            "x": tx,
            "y": ty,
            "raw_output": txt,
            "model": self.model_id,
            "inference_ms": round((time.perf_counter() - t0) * 1000.0, 2),
        }


class _Srv(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True
    allow_reuse_address = True


def main() -> None:
    ap = argparse.ArgumentParser(description="Local RTX 4070 CUDA Vision Grounder + Fast Logprobs Decider")
    ap.add_argument("--host", default="127.0.0.1")
    ap.add_argument("--port", type=int, default=8014)
    ap.add_argument("--model", default=DEFAULT_MODEL_ID)
    ap.add_argument("--no-4bit", action="store_true")
    ap.add_argument("--idle-unload", type=float, default=300.0, help="Idle seconds before unloading VRAM (D3cold-safe)")
    ap.add_argument("--max-image-side", type=int, default=960)
    ap.add_argument("--eager", action="store_true")
    args = ap.parse_args()

    eng = LocalVlmEngine(
        model_id=args.model,
        load_in_4bit=(not args.no_4bit),
        idle_unload_s=args.idle_unload,
        max_image_side=args.max_image_side,
    )
    eng.start_reaper()
    if args.eager:
        t0 = time.perf_counter()
        with eng._lock:
            eng._ensure_loaded_locked()
        print(f"[local-vlm] eagerly loaded {args.model} ({eng.device_label}) in {(time.perf_counter()-t0)*1000:.0f}ms", flush=True)

    class Handler(http.server.BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"
        disable_nagle_algorithm = True

        def log_message(self, fmt: str, *a: Any) -> None:  # noqa: A002
            return

        def _json(self, code: int, obj: dict[str, Any]) -> None:
            raw = json.dumps(obj).encode("utf-8")
            self.send_response(code)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(raw)))
            self.end_headers()
            self.wfile.write(raw)

        def do_GET(self) -> None:
            p = self.path.split("?", 1)[0]
            if p in ("/health", "/status"):
                self._json(200, {
                    "ok": True,
                    "model": eng.model_id,
                    "loaded": eng.loaded,
                    "device": eng.device_label,
                    "requests_served": eng.requests_served,
                    "last_ms": eng.last_ms,
                    "idle_unload_s": eng.idle_unload_s,
                })
                return
            if p == "/v1/models":
                self._json(200, {
                    "object": "list",
                    "data": [{"id": eng.model_id, "object": "model", "owned_by": "ghosthand-local-vlm"}],
                })
                return
            self._json(404, {"ok": False, "error": "not found"})

        def do_POST(self) -> None:
            p = self.path.split("?", 1)[0]
            cl = int(self.headers.get("Content-Length") or 0)
            if cl < 0 or cl > 16 * 1024 * 1024:
                self._json(413, {"ok": False, "error": "payload too large"})
                return
            body = json.loads(self.rfile.read(cl).decode("utf-8")) if cl > 0 else {}
            if p == "/unload":
                self._json(200, {"ok": True, "unloaded": eng.unload()})
                return
            if p == "/ground":
                try:
                    out = eng.ground_click(
                        str(body.get("image_b64") or ""),
                        str(body.get("instruction") or ""),
                        int(body.get("width") or 1920),
                        int(body.get("height") or 1200),
                    )
                    self._json(200, out)
                except Exception as err:
                    self._json(500, {"ok": False, "error": str(err)})
                return
            if p == "/v1/chat/completions":
                try:
                    stream = bool(body.get("stream", False))
                    res = eng.chat_completion(body)
                    if not stream:
                        self._json(200, res)
                        return
                    # Emit OpenAI SSE chunks (keeps ghosthand_stream.py 100% compatible)
                    txt = str((((res.get("choices") or [{}])[0].get("message") or {}).get("content")) or "")
                    chunks = []
                    for line in txt.splitlines(keepends=True) or [txt]:
                        ev = {
                            "id": res["id"],
                            "object": "chat.completion.chunk",
                            "created": res["created"],
                            "model": res["model"],
                            "choices": [{"index": 0, "delta": {"content": line}, "finish_reason": None}],
                        }
                        chunks.append(f"data: {json.dumps(ev)}\n\n".encode("utf-8"))
                    final_ev = {
                        "id": res["id"],
                        "object": "chat.completion.chunk",
                        "created": res["created"],
                        "model": res["model"],
                        "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
                        "usage": res.get("usage"),
                    }
                    chunks.append(f"data: {json.dumps(final_ev)}\n\n".encode("utf-8"))
                    chunks.append(b"data: [DONE]\n\n")
                    payload = b"".join(chunks)
                    self.send_response(200)
                    self.send_header("Content-Type", "text/event-stream")
                    self.send_header("Cache-Control", "no-cache")
                    self.send_header("Content-Length", str(len(payload)))
                    self.end_headers()
                    self.wfile.write(payload)
                except Exception as err:
                    self._json(500, {"ok": False, "error": str(err)})
                return
            self._json(404, {"ok": False, "error": "not found"})

    srv = _Srv((args.host, args.port), Handler)
    signal.signal(signal.SIGTERM, lambda *_: threading.Thread(target=srv.shutdown, daemon=True).start())
    signal.signal(signal.SIGINT, lambda *_: threading.Thread(target=srv.shutdown, daemon=True).start())
    print(f"[local-vlm] ready on http://{args.host}:{args.port} model={args.model} idle_unload={args.idle_unload}s", flush=True)
    try:
        srv.serve_forever()
    finally:
        eng.stop()


if __name__ == "__main__":
    main()
