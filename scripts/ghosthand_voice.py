#!/usr/bin/env python3
"""Always-On Native PipeWire Voice Daemon (`ghosthand_voice.py`).

Captures 16 kHz PCM16 directly from your system PipeWire mic (`sounddevice`) at 20 ms
frames — works OS-wide across EVERY window even when Modesty Desktop is closed!

Pipeline:
  - Adaptive RMS + Zero-Crossing speech VAD (rejects short keyboard clicks < 140 ms & fans)
  - Speech-Start Gaze Latch (`POST :8769/voice_state`) so reticle pulses white & locks aim
  - Zero-tempfile GPU transcription (`POST http://127.0.0.1:8120/stt/pcm`)
  - Wake-word gate (`"Ghosthand ..."`, default):
      * No wake word -> Look-to-Dictate (`POST :8769/uinput/dictate`, auto-muted when away!)
      * `"Ghosthand ..."` -> instant Wayland `/uinput/*` (click/scroll/key/recenter) or
        Ghosthand `:8767/act_intent` (open apps, click buttons, VLM actions)
  - Local HTTP control API on `:8768` (`/health`, `/pause`, `/resume`, `/toggle`).
"""
from __future__ import annotations

import argparse
import http.server
import json
import os
import queue
import re
import signal
import socketserver
import threading
import time
import urllib.request
from typing import Any

import numpy as np

try:
    import sounddevice as sd  # type: ignore
except Exception:
    sd = None

SAMPLE_RATE = 16000
BLOCK_SAMPLES = 320  # 20 ms frames
DEFAULT_PORT = 8768
DEFAULT_STT_URL = os.environ.get("MODESTY_STT_URL", "http://127.0.0.1:8120/stt/pcm")
DEFAULT_SIGHT_URL = os.environ.get("MODESTY_SIGHT_URL", "http://127.0.0.1:8769").rstrip("/")
DEFAULT_GHOSTHAND_URL = os.environ.get("MODESTY_GHOSTHAND_URL", "http://127.0.0.1:8767").rstrip("/")

_WAKE_RE = re.compile(
    r"^\s*(?:(?:hey|ok|okay|yo)[\s,]+)?(?:ghost\s*-?\s*hands?)\b[\s,:.\-!]*",
    re.IGNORECASE,
)


def strip_wake_word(text: str) -> str | None:
    """Return command remainder if transcript begins with the 'Ghosthand' wake word."""
    s = (text or "").strip()
    if not s:
        return None
    m = _WAKE_RE.match(s)
    if not m:
        return None
    return s[m.end() :].strip()


def _http_post_json(url: str, body: dict[str, Any], timeout: float = 2.0) -> dict[str, Any] | None:
    try:
        raw = json.dumps(body).encode("utf-8")
        req = urllib.request.Request(url, data=raw, headers={"Content-Type": "application/json"}, method="POST")
        with urllib.request.urlopen(req, timeout=timeout) as r:
            return json.loads(r.read().decode("utf-8"))
    except Exception:
        return None


def _stt_pcm(pcm16_bytes: bytes, stt_url: str, language: str = "en") -> tuple[str, float]:
    t0 = time.perf_counter()
    try:
        url = f"{stt_url}?sample_rate={SAMPLE_RATE}&language={language}"
        req = urllib.request.Request(
            url,
            data=pcm16_bytes,
            headers={"Content-Type": "application/octet-stream"},
            method="POST",
        )
        with urllib.request.urlopen(req, timeout=4.0) as r:
            d = json.loads(r.read().decode("utf-8"))
            return str(d.get("text") or "").strip(), (time.perf_counter() - t0) * 1000.0
    except Exception:
        return "", (time.perf_counter() - t0) * 1000.0


class AdaptiveSpeechVad:
    """20ms frame speech VAD with adaptive noise floor + keyboard-clack ZCR filter."""

    def __init__(self, short_silence_ms: int = 300, long_silence_ms: int = 480) -> None:
        self.short_silence_ms = short_silence_ms
        self.long_silence_ms = long_silence_ms
        self.noise_rms = 0.008
        self.speaking = False
        self.speech_ms = 0
        self.silence_ms = 0
        self.consecutive_voiced = 0

    def reset(self) -> None:
        self.speaking = False
        self.speech_ms = 0
        self.silence_ms = 0
        self.consecutive_voiced = 0

    def push(self, pcm_i16: np.ndarray) -> str:
        x = pcm_i16.astype(np.float32) / 32768.0
        rms = float(np.sqrt(np.mean(x * x)) + 1e-9)
        zc = float(np.mean(np.abs(np.diff(np.signbit(x)))))
        frame_ms = int(round(1000.0 * x.size / float(SAMPLE_RATE)))
        # Human speech ZCR lives in [0.015 .. 0.38]; pure hiss/clicks sit outside or are <60ms
        thresh = max(0.014, self.noise_rms * 2.8)
        voiced = (rms >= thresh) and (0.012 <= zc <= 0.40)

        if not self.speaking:
            if not voiced:
                self.noise_rms = self.noise_rms * 0.96 + rms * 0.04
                self.consecutive_voiced = 0
                return "none"
            self.consecutive_voiced += 1
            if self.consecutive_voiced >= 3:  # 60ms continuous speech rejects keystroke spikes!
                self.speaking = True
                self.speech_ms = self.consecutive_voiced * frame_ms
                self.silence_ms = 0
                return "start"
            return "none"

        if voiced:
            self.speech_ms += frame_ms
            self.silence_ms = 0
            return "none"
        self.silence_ms += frame_ms
        end_ms = self.short_silence_ms if self.speech_ms <= 1600 else self.long_silence_ms
        if self.silence_ms >= end_ms:
            had_speech = self.speech_ms >= 180
            self.reset()
            return "ready" if had_speech else "none"
        return "none"


class AlwaysOnVoiceDaemon:
    def __init__(
        self,
        *,
        stt_url: str = DEFAULT_STT_URL,
        sight_url: str = DEFAULT_SIGHT_URL,
        ghosthand_url: str = DEFAULT_GHOSTHAND_URL,
        device: int | str | None = None,
        wake_word_only: bool = True,
    ) -> None:
        self.stt_url = stt_url
        self.sight_url = sight_url
        self.ghosthand_url = ghosthand_url
        self.device = device
        self.wake_word_only = bool(wake_word_only)
        self.paused = False
        self.mic_open = False
        self.mic_error: str | None = None
        self.utterances = 0
        self.last_transcript = ""
        self.last_action = ""
        self._stop = threading.Event()
        self._audio_q: queue.Queue[bytes] = queue.Queue(maxsize=250)
        self._thread: threading.Thread | None = None

    def start(self) -> None:
        self._thread = threading.Thread(target=self._run, daemon=True)
        self._thread.start()

    def stop(self) -> None:
        self._stop.set()
        if self._thread is not None:
            self._thread.join(timeout=2.0)

    def _dispatch_command(self, cmd: str) -> str:
        low = cmd.lower().strip(" .!?")
        if low in ("click", "click that", "click here", "click this", "tap that"):
            _http_post_json(f"{self.sight_url}/uinput/click", {"button": "left", "count": 1})
            return f"uinput:click ({cmd})"
        if low in ("double click", "double click that", "double click here"):
            _http_post_json(f"{self.sight_url}/uinput/click", {"button": "left", "count": 2})
            return f"uinput:double_click ({cmd})"
        if low in ("right click", "right click that", "right click here"):
            _http_post_json(f"{self.sight_url}/uinput/click", {"button": "right", "count": 1})
            return f"uinput:right_click ({cmd})"
        if low.startswith("scroll down"):
            ticks = -10 if ("lot" in low or "page" in low) else -5
            _http_post_json(f"{self.sight_url}/uinput/scroll", {"ticks": ticks})
            return f"uinput:scroll_down ({cmd})"
        if low.startswith("scroll up"):
            ticks = 10 if ("lot" in low or "page" in low) else 5
            _http_post_json(f"{self.sight_url}/uinput/scroll", {"ticks": ticks})
            return f"uinput:scroll_up ({cmd})"
        if low in ("press enter", "hit enter", "enter"):
            _http_post_json(f"{self.sight_url}/uinput/key", {"key": "enter"})
            return "uinput:enter"
        if low in ("escape", "press escape"):
            _http_post_json(f"{self.sight_url}/uinput/key", {"key": "escape"})
            return "uinput:escape"
        if low in ("recenter", "recenter eyes", "recenter gaze"):
            _http_post_json(f"{self.sight_url}/calibrate/recenter", {"nx": 0.5, "ny": 0.5})
            return "sight:recenter"
        # Explicit wake-word dictation: "Ghosthand type <text>" or "Ghosthand dictate <text>"
        m_type = re.match(r"^(?:type|dictate|write)\s+(.+)$", cmd, re.IGNORECASE)
        if m_type:
            to_type = m_type.group(1).strip()
            _http_post_json(
                f"{self.sight_url}/uinput/dictate",
                {"text": to_type, "click_to_focus": False, "auto_enter": False},
                timeout=1.5,
            )
            return f"uinput:type ({to_type})"
        res = _http_post_json(
            f"{self.ghosthand_url}/act_intent",
            {"goal": cmd, "workspace": "desktop", "verify": True},
            timeout=5.0,
        )
        return f"ghosthand:act_intent ok={bool((res or {}).get('executed'))}"

    def _handle_utterance(self, pcm_bytes: bytes) -> None:
        try:
            text, stt_ms = _stt_pcm(pcm_bytes, self.stt_url)
            if not text:
                return
            self.utterances += 1
            self.last_transcript = text
            cmd = strip_wake_word(text)
            if cmd is not None:
                if cmd:
                    _http_post_json(f"{self.sight_url}/voice_state", {"state": "wake", "latch": False}, timeout=0.2)
                    act = self._dispatch_command(cmd)
                    self.last_action = f"wake:{act} ({stt_ms:.0f}ms)"
            elif not self.wake_word_only:
                res = _http_post_json(
                    f"{self.sight_url}/uinput/dictate",
                    {"text": text, "click_to_focus": True, "auto_enter": False},
                    timeout=1.5,
                )
                if res and res.get("muted_away"):
                    self.last_action = "muted_away"
                else:
                    self.last_action = f"dictated ({stt_ms:.0f}ms)"
            else:
                self.last_action = "ignored:no_wake_word"
        finally:
            _http_post_json(f"{self.sight_url}/voice_state", {"state": "idle", "latch": False}, timeout=0.2)

    def _run(self) -> None:
        if sd is None:
            self.mic_error = "sounddevice not installed"
            return

        def cb(indata: Any, _frames: int, _t: Any, _status: Any) -> None:
            if self.paused:
                return
            try:
                self._audio_q.put_nowait(bytes(indata))
            except queue.Full:
                pass

        vad = AdaptiveSpeechVad()
        pre_ring: list[bytes] = []
        buf = bytearray()
        try:
            with sd.RawInputStream(
                samplerate=SAMPLE_RATE,
                blocksize=BLOCK_SAMPLES,
                channels=1,
                dtype="int16",
                device=self.device,
                callback=cb,
            ):
                self.mic_open = True
                self.mic_error = None
                while not self._stop.is_set():
                    try:
                        chunk = self._audio_q.get(timeout=0.1)
                    except queue.Empty:
                        continue
                    arr = np.frombuffer(chunk, dtype=np.int16)
                    tr = vad.push(arr)
                    if tr == "start":
                        buf.clear()
                        for pre in pre_ring:
                            buf.extend(pre)
                        buf.extend(chunk)
                        # Speech-Start Gaze Latch!
                        threading.Thread(
                            target=_http_post_json,
                            args=(f"{self.sight_url}/voice_state", {"state": "listening", "latch": True}, 0.2),
                            daemon=True,
                        ).start()
                    elif vad.speaking or tr == "ready":
                        if len(buf) < SAMPLE_RATE * 2 * 18:
                            buf.extend(chunk)
                        if tr == "ready":
                            utt = bytes(buf)
                            buf.clear()
                            threading.Thread(target=self._handle_utterance, args=(utt,), daemon=True).start()
                    else:
                        pre_ring.append(chunk)
                        if len(pre_ring) > 8:  # 160ms pre-roll so first syllable is never clipped!
                            pre_ring.pop(0)
        except Exception as err:
            self.mic_error = str(err)
        finally:
            self.mic_open = False


class _Srv(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True
    allow_reuse_address = True


def _selftest() -> None:
    assert strip_wake_word("Ghosthand click that") == "click that"
    assert strip_wake_word("Hey ghost hand, scroll down") == "scroll down"
    assert strip_wake_word("git status") is None
    vad = AdaptiveSpeechVad()
    quiet = np.zeros(BLOCK_SAMPLES, dtype=np.int16)
    t = np.arange(BLOCK_SAMPLES, dtype=np.float32) / SAMPLE_RATE
    speech = (np.sin(2 * np.pi * 420.0 * t) * 7000.0).astype(np.int16)
    for _ in range(5):
        assert vad.push(quiet) == "none"
    started = False
    for _ in range(5):
        if vad.push(speech) == "start":
            started = True
    assert started
    for _ in range(12):
        vad.push(speech)
    ended = False
    for _ in range(20):
        if vad.push(quiet) == "ready":
            ended = True
            break
    assert ended
    print(json.dumps({"ok": True, "sounddevice_available": sd is not None}))


def main() -> None:
    ap = argparse.ArgumentParser(description="Always-On PipeWire Voice Daemon for Ghosthand Sight")
    ap.add_argument("--host", default="127.0.0.1")
    ap.add_argument("--port", type=int, default=DEFAULT_PORT)
    ap.add_argument("--stt-url", default=DEFAULT_STT_URL)
    ap.add_argument("--sight-url", default=DEFAULT_SIGHT_URL)
    ap.add_argument("--ghosthand-url", default=DEFAULT_GHOSTHAND_URL)
    ap.add_argument("--wake-word-only", action="store_true", default=True, help="Ignore all speech without 'Ghosthand' wake word (default)")
    ap.add_argument("--allow-dictate", action="store_true", help="Enable unprompted Look-to-Dictate without wake word")
    ap.add_argument("--selftest", action="store_true")
    args = ap.parse_args()
    if args.selftest:
        _selftest()
        return

    daemon = AlwaysOnVoiceDaemon(
        stt_url=args.stt_url,
        sight_url=args.sight_url,
        ghosthand_url=args.ghosthand_url,
        wake_word_only=(not args.allow_dictate),
    )
    daemon.start()

    class Handler(http.server.BaseHTTPRequestHandler):
        def log_message(self, fmt: str, *a: Any) -> None:  # noqa: A002
            return

        def _json(self, code: int, obj: Any) -> None:
            raw = json.dumps(obj).encode("utf-8")
            self.send_response(code)
            self.send_header("Access-Control-Allow-Origin", "*")
            self.send_header("Access-Control-Allow-Methods", "GET, POST, OPTIONS")
            self.send_header("Access-Control-Allow-Headers", "Content-Type")
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(raw)))
            self.end_headers()
            self.wfile.write(raw)

        def do_OPTIONS(self) -> None:
            self.send_response(204)
            self.send_header("Access-Control-Allow-Origin", "*")
            self.send_header("Access-Control-Allow-Methods", "GET, POST, OPTIONS")
            self.send_header("Access-Control-Allow-Headers", "Content-Type")
            self.send_header("Content-Length", "0")
            self.end_headers()

        def do_GET(self) -> None:
            p = self.path.split("?", 1)[0]
            if p == "/health":
                self._json(200, {
                    "ok": True,
                    "mic_open": daemon.mic_open,
                    "mic_error": daemon.mic_error,
                    "paused": daemon.paused,
                    "wake_word_only": daemon.wake_word_only,
                    "utterances": daemon.utterances,
                    "last_transcript": daemon.last_transcript,
                    "last_action": daemon.last_action,
                })
                return
            self._json(404, {"ok": False})

        def do_POST(self) -> None:
            p = self.path.split("?", 1)[0]
            if p == "/pause":
                daemon.paused = True
                self._json(200, {"ok": True, "paused": True})
                return
            if p == "/resume":
                daemon.paused = False
                self._json(200, {"ok": True, "paused": False})
                return
            if p == "/toggle":
                daemon.paused = not daemon.paused
                self._json(200, {"ok": True, "paused": daemon.paused})
                return
            self._json(404, {"ok": False})

    srv = _Srv((args.host, args.port), Handler)
    signal.signal(signal.SIGTERM, lambda *_: threading.Thread(target=srv.shutdown, daemon=True).start())
    signal.signal(signal.SIGINT, lambda *_: threading.Thread(target=srv.shutdown, daemon=True).start())
    print(f"Ghosthand Always-On Voice ready on http://{args.host}:{args.port}", flush=True)
    try:
        srv.serve_forever()
    finally:
        daemon.stop()


if __name__ == "__main__":
    main()
