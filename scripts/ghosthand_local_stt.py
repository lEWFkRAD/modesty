#!/usr/bin/env python3
"""Local RTX 4070 CUDA Faster-Whisper STT Daemon (`ghosthand-local-stt.service`).

Eliminates the ~80-160ms SSH tunnel hop to onyx for voice commands by running
CTranslate2 FP16 Whisper (`base.en` default, ~250MB VRAM, ~20-40ms/utterance)
locally on the laptop GPU, with a D3cold-safe idle VRAM reaper.

API (drop-in match for `ghosthand_voice.py`):
  POST http://127.0.0.1:8125/stt/pcm?sample_rate=16000&language=en
  GET  http://127.0.0.1:8125/health
  POST http://127.0.0.1:8125/unload
"""
from __future__ import annotations

import argparse
import ctypes
import gc
import glob
import http.server
import json
import os
import signal
import site
import socketserver
import threading
import time
import urllib.parse
from typing import Any

import numpy as np


def _preload_venv_cuda_libs() -> list[str]:
    """Preload bundled pip nvidia-cublas / nvidia-cudnn shared libraries so CTranslate2 finds them."""
    loaded: list[str] = []
    lib_dirs: list[str] = []
    for sp in site.getsitepackages():
        lib_dirs.extend(glob.glob(os.path.join(sp, "nvidia", "*", "lib")))
    # Load cublas / cudnn core libs with RTLD_GLOBAL in dependency order
    priority = (
        "libnvrtc.so.12",
        "libcublasLt.so.12",
        "libcublas.so.12",
        "libcudnn.so.9",
        "libcudnn_ops.so.9",
        "libcudnn_cnn.so.9",
    )
    for name in priority:
        for d in lib_dirs:
            p = os.path.join(d, name)
            if os.path.isfile(p):
                try:
                    ctypes.CDLL(p, mode=ctypes.RTLD_GLOBAL)
                    loaded.append(name)
                    break
                except OSError:
                    pass
    return loaded


_PRELOADED_CUDA = _preload_venv_cuda_libs()


class LocalWhisperEngine:
    def __init__(
        self,
        model_name: str = "base.en",
        *,
        device: str = "cuda",
        compute_type: str = "float16",
        idle_unload_s: float = 300.0,
    ) -> None:
        self.model_name = model_name
        self.device = device
        self.compute_type = compute_type
        self.idle_unload_s = max(0.0, float(idle_unload_s))
        self._lock = threading.Lock()
        self._model: Any = None
        self.loaded: bool = False
        self.active_device: str = "unloaded"
        self.last_used_ts: float = 0.0
        self.last_stt_ms: float = 0.0
        self.utterances: int = 0
        self._stop = threading.Event()
        self._reaper: threading.Thread | None = None

    def start_reaper(self) -> None:
        if self.idle_unload_s <= 0 or self._reaper is not None:
            return
        self._reaper = threading.Thread(target=self._reaper_loop, daemon=True, name="stt-idle-reaper")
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
            if not self.loaded and self._model is None:
                return False
            self._model = None
            self.loaded = False
            self.active_device = "unloaded"
        gc.collect()
        return True

    def _ensure_loaded_locked(self) -> Any:
        if self._model is not None:
            return self._model
        from faster_whisper import WhisperModel

        try:
            self._model = WhisperModel(self.model_name, device=self.device, compute_type=self.compute_type)
            self.active_device = f"{self.device}:{self.compute_type}"
        except Exception:
            self._model = WhisperModel(self.model_name, device="cpu", compute_type="int8")
            self.active_device = "cpu:int8"
        self.loaded = True
        self.last_used_ts = time.monotonic()
        return self._model

    def warmup(self) -> float:
        t0 = time.perf_counter()
        with self._lock:
            model = self._ensure_loaded_locked()
            # Run 0.5s silence through encoder/decoder to initialize cuBLAS/cuDNN kernels
            dummy = np.zeros(8000, dtype=np.float32)
            segs, _ = model.transcribe(dummy, beam_size=1, language="en", vad_filter=False)
            for _ in segs:
                pass
            self.last_used_ts = time.monotonic()
        return (time.perf_counter() - t0) * 1000.0

    def transcribe_pcm16(self, pcm_bytes: bytes, sample_rate: int = 16000, language: str = "en") -> dict[str, Any]:
        if not pcm_bytes or len(pcm_bytes) < 320:
            return {"ok": True, "text": "", "stt_ms": 0.0, "device": self.active_device}
        t0 = time.perf_counter()
        audio = np.frombuffer(pcm_bytes, dtype=np.int16).astype(np.float32) / 32768.0
        # Fast digital-silence guard (<0.05 ms) — avoids Whisper decoder fallback on empty buffers
        if float(np.sqrt(np.mean(audio * audio))) < 0.0015:
            return {"ok": True, "text": "", "stt_ms": round((time.perf_counter() - t0) * 1000.0, 2), "device": self.active_device, "model": self.model_name}
        if sample_rate != 16000 and sample_rate > 0 and audio.size > 0:
            # Fast linear resample to 16 kHz if caller sent another rate
            n_out = max(1, int(round(audio.size * 16000.0 / float(sample_rate))))
            x_old = np.linspace(0.0, 1.0, audio.size, dtype=np.float32)
            x_new = np.linspace(0.0, 1.0, n_out, dtype=np.float32)
            audio = np.interp(x_new, x_old, audio).astype(np.float32)
        with self._lock:
            model = self._ensure_loaded_locked()
            lang_arg = (language or "en").split("-", 1)[0]
            if self.model_name.endswith(".en"):
                lang_arg = "en"
            segs, _info = model.transcribe(
                audio,
                beam_size=1,
                best_of=1,
                temperature=0.0,
                language=lang_arg,
                condition_on_previous_text=False,
                vad_filter=False,
                without_timestamps=True,
                no_speech_threshold=0.6,
                max_new_tokens=64,
            )
            text = " ".join(s.text.strip() for s in segs if s.text and s.text.strip()).strip()
            self.last_used_ts = time.monotonic()
            self.utterances += 1
        stt_ms = round((time.perf_counter() - t0) * 1000.0, 2)
        self.last_stt_ms = stt_ms
        return {
            "ok": True,
            "text": text,
            "stt_ms": stt_ms,
            "device": self.active_device,
            "model": self.model_name,
        }


class _Srv(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True
    allow_reuse_address = True


def main() -> None:
    ap = argparse.ArgumentParser(description="Local RTX 4070 CUDA Faster-Whisper STT daemon")
    ap.add_argument("--host", default="127.0.0.1")
    ap.add_argument("--port", type=int, default=8125)
    ap.add_argument("--model", default=os.environ.get("GHOSTHAND_STT_MODEL", "base.en"))
    ap.add_argument("--device", default="cuda")
    ap.add_argument("--compute-type", default="float16")
    ap.add_argument("--idle-unload", type=float, default=300.0, help="Idle seconds before unloading VRAM (D3cold-safe)")
    ap.add_argument("--eager", action="store_true", help="Warm up CUDA model on startup")
    args = ap.parse_args()

    eng = LocalWhisperEngine(
        model_name=args.model,
        device=args.device,
        compute_type=args.compute_type,
        idle_unload_s=args.idle_unload,
    )
    eng.start_reaper()
    if args.eager:
        ms = eng.warmup()
        print(f"[local-stt] warmed {args.model} ({eng.active_device}) in {ms:.1f}ms", flush=True)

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
                    "model": eng.model_name,
                    "loaded": eng.loaded,
                    "device": eng.active_device,
                    "cuda_libs_preloaded": _PRELOADED_CUDA,
                    "utterances": eng.utterances,
                    "last_stt_ms": eng.last_stt_ms,
                    "idle_unload_s": eng.idle_unload_s,
                })
                return
            self._json(404, {"ok": False, "error": "not found"})

        def do_POST(self) -> None:
            parsed = urllib.parse.urlsplit(self.path)
            if parsed.path == "/unload":
                self._json(200, {"ok": True, "unloaded": eng.unload()})
                return
            if parsed.path == "/stt/pcm":
                cl = int(self.headers.get("Content-Length") or 0)
                if cl <= 0 or cl > 16 * 1024 * 1024:
                    self._json(400, {"ok": False, "error": "invalid PCM payload size"})
                    return
                raw = self.rfile.read(cl)
                qs = urllib.parse.parse_qs(parsed.query)
                sr = int((qs.get("sample_rate") or ["16000"])[0])
                lang = str((qs.get("language") or ["en"])[0])
                try:
                    self._json(200, eng.transcribe_pcm16(raw, sample_rate=sr, language=lang))
                except Exception as err:
                    self._json(500, {"ok": False, "error": str(err)})
                return
            self._json(404, {"ok": False, "error": "not found"})

    srv = _Srv((args.host, args.port), Handler)
    signal.signal(signal.SIGTERM, lambda *_: threading.Thread(target=srv.shutdown, daemon=True).start())
    signal.signal(signal.SIGINT, lambda *_: threading.Thread(target=srv.shutdown, daemon=True).start())
    print(f"[local-stt] ready on http://{args.host}:{args.port} model={args.model} idle_unload={args.idle_unload}s", flush=True)
    try:
        srv.serve_forever()
    finally:
        eng.stop()


if __name__ == "__main__":
    main()
