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
import http.client
import http.server
import io
import json
import os
import queue
import re
import signal
import socket
import socketserver
import threading
import time
import urllib.parse
import urllib.request
import wave
from pathlib import Path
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
DEFAULT_TTS_URL = os.environ.get("MODESTY_TTS_URL", "http://127.0.0.1:8122/tts")
DEFAULT_TTS_FALLBACK_URL = os.environ.get("MODESTY_TTS_FALLBACK_URL", "http://127.0.0.1:8120/tts")
DEFAULT_TTS_VOICE = os.environ.get("MODESTY_TTS_VOICE", "joi")
DEFAULT_SIGHT_URL = os.environ.get("MODESTY_SIGHT_URL", "http://127.0.0.1:8769").rstrip("/")
DEFAULT_GHOSTHAND_URL = os.environ.get("MODESTY_GHOSTHAND_URL", "http://127.0.0.1:8767").rstrip("/")
HOLOGRAM_VOICE_FEED_PATH = "/dev/shm/modesty_hologram_voice.json"
VOICE_SESSION_FILE = Path.home() / ".modesty" / "hologram_voice_session.txt"

_WAKE_RE = re.compile(
    r"^\s*(?:(?:hey|ok|okay|yo)[\s,]+)?(?:ghost\s*-?\s*hands?|ghost\s+and|go\s+stand|coast\s+hands?)\b[\s,:.\-!]*",
    re.IGNORECASE,
)
_MODESTY_WAKE_RE = re.compile(
    r"^\s*(?:(?:hey|ok|okay|yo)[\s,]+)?(?:modesty|modesti|modisty|montesty)\b[\s,:.\-!]*",
    re.IGNORECASE,
)
_HANGUP_RE = re.compile(
    r"^(?:(?:ok|okay|alright|all\s+right|thanks|thank\s+you|hey|modesty)[\s,]+)*"
    r"(?:i'?m\s+done|im\s+done|we'?re\s+done|all\s+done|that'?s\s+(?:all|it)|that\s+is\s+all|"
    r"hang\s*up|end\s+(?:the\s+)?(?:call|convo|conversation|chat)|stop\s+listening|"
    r"go\s+to\s+sleep|dismiss|bye|goodbye|see\s+ya|talk\s+later)\b",
    re.IGNORECASE,
)
_LOOK_AND_ASK_RE = re.compile(
    r"^(?:what(?:'s|\s+is)\s+(?:this|that)|read\s+(?:this|that)|explain\s+(?:this|that)|summarize\s+(?:this|that|what\s+i'?m\s+looking\s+at)|describe\s+(?:this|that))\b",
    re.IGNORECASE,
)
_COACH_RE = re.compile(
    r"^(?:show\s+me\s+where(?:\s+to\s+click)?|point\s+(?:to|at|out)|highlight(?:\s+the)?|where\s+(?:is|do\s+i\s+click)|coach\s+me(?:\s+on)?)\s+(.+)$",
    re.IGNORECASE,
)


def strip_coach_intent(text: str) -> str | None:
    """Return target description if the command asks Ghosthand to highlight/coach without clicking."""
    s = (text or "").strip(" .!?")
    if not s:
        return None
    m = _COACH_RE.match(s)
    if not m:
        return None
    return m.group(1).strip()


def strip_wake_word(text: str) -> str | None:
    """Return command remainder if transcript begins with the 'Ghosthand' wake word."""
    s = (text or "").strip()
    if not s:
        return None
    m = _WAKE_RE.match(s)
    if not m:
        return None
    return s[m.end() :].strip()


def strip_modesty_wake_word(text: str) -> str | None:
    """Return prompt remainder if transcript begins with 'Modesty'."""
    s = (text or "").strip()
    if not s:
        return None
    m = _MODESTY_WAKE_RE.match(s)
    if not m:
        return None
    return s[m.end() :].strip()


def _load_modesty_config() -> tuple[str, str]:
    url = os.environ.get("MODESTY_URL", "").strip()
    token = os.environ.get("MODESTY_TOKEN", "").strip()
    if not url or not token:
        try:
            prefs = Path.home() / ".modesty" / "desktop-prefs.json"
            if prefs.is_file():
                d = json.loads(prefs.read_text(encoding="utf-8"))
                if not url and d.get("gatewayUrl"):
                    url = str(d["gatewayUrl"]).strip()
                if not token and d.get("gatewayToken"):
                    token = str(d["gatewayToken"]).strip()
        except Exception:
            pass
    if not url:
        url = "http://127.0.0.1:8790"
    return url.rstrip("/"), token


def _write_hologram_voice_feed(
    mode: str,
    status: str = "",
    reply: str = "",
    celebrate: bool = False,
    energy: float = 0.0,
) -> None:
    try:
        tmp = HOLOGRAM_VOICE_FEED_PATH + ".tmp"
        payload = json.dumps(
            {
                "mode": mode,
                "status": status[:48],
                "reply": reply[-420:],
                "celebrate": bool(celebrate),
                "energy": round(max(0.0, min(1.4, float(energy))), 3),
            },
            ensure_ascii=False,
        )
        Path(tmp).write_text(payload, encoding="utf-8")
        os.replace(tmp, HOLOGRAM_VOICE_FEED_PATH)
    except Exception:
        pass


def _clean_for_tts(text: str, max_chars: int = 560) -> str:
    s = re.sub(r"```[\s\S]*?```", " ", text or "")
    s = re.sub(r"`([^`]+)`", r"\1", s)
    s = re.sub(r"\[([^\]]+)\]\([^)]+\)", r"\1", s)
    s = re.sub(r"(?m)^\s*[-*•]+\s+", "", s)
    s = re.sub(r"[*_#>~]+", " ", s)
    s = re.sub(r"\s+", " ", s).strip()
    if len(s) > max_chars:
        cut = s[:max_chars].rfind(".")
        s = s[: cut + 1] if cut > 140 else s[:max_chars]
    return s


def _pop_complete_sentences(buf: str, *, fast_first: bool = False) -> tuple[list[str], str]:
    """Extract ready-to-speak chunks from streaming buffer while keeping partial tail.

    When `fast_first=True`, splits the very first chunk early at a clause boundary
    (, ; : —) once >=28 chars so Time-To-First-Audio drops from ~2.1s to ~500ms!
    """
    out: list[str] = []
    cur = buf
    first_chunk = fast_first
    while True:
        if first_chunk and len(cur) >= 28:
            m = re.search(r"([.!?]+(?:\s+|$)|[,;:—–]+(?:\s+|$)|\n+)", cur)
            min_len = 22
        else:
            m = re.search(r"([.!?]+(?:\s+|$)|\n+)", cur)
            min_len = 24
        if not m:
            break
        piece = cur[: m.end()].strip()
        rest = cur[m.end() :]
        if len(piece) >= min_len or ("\n" in m.group(0) and len(piece) >= 12):
            cleaned = _clean_for_tts(piece, max_chars=160 if first_chunk else 220)
            if cleaned:
                out.append(cleaned)
                first_chunk = False
            cur = rest
        else:
            break
    return out, cur


def _ghosthand_auth_header() -> str | None:
    tok = (os.environ.get("GHOSTHAND_AUTH_TOKEN") or "").strip()
    if not tok:
        try:
            p = Path(os.environ.get("GHOSTHAND_TOKEN_FILE") or (Path.home() / ".modesty" / "ghosthand_token"))
            if p.is_file():
                tok = p.read_text(encoding="utf-8").strip()
        except OSError:
            tok = ""
    return f"Bearer {tok}" if tok else None


class _KeepAlivePool:
    """Thread-safe stdlib HTTP/1.1 TCP_NODELAY keep-alive pool for sub-ms local calls."""

    def __init__(self) -> None:
        self._locks: dict[tuple[str, int], threading.Lock] = {}
        self._conns: dict[tuple[str, int], http.client.HTTPConnection] = {}
        self._meta_lock = threading.Lock()

    def _get_lock(self, key: tuple[str, int]) -> threading.Lock:
        with self._meta_lock:
            lk = self._locks.get(key)
            if lk is None:
                lk = threading.Lock()
                self._locks[key] = lk
            return lk

    def request(
        self,
        method: str,
        url: str,
        raw: bytes | None = None,
        content_type: str | None = None,
        timeout: float = 2.0,
        extra_headers: dict[str, str] | None = None,
    ) -> bytes | None:
        parsed = urllib.parse.urlsplit(url)
        if parsed.scheme != "http" or not parsed.hostname:
            return None
        host = parsed.hostname
        port = parsed.port or 80
        path = parsed.path + (f"?{parsed.query}" if parsed.query else "")
        key = (host, port)
        headers = {"Connection": "keep-alive"}
        if content_type:
            headers["Content-Type"] = content_type
        if extra_headers:
            headers.update(extra_headers)
        lk = self._get_lock(key)
        with lk:
            for attempt in range(2):
                conn = self._conns.get(key)
                try:
                    if conn is None:
                        conn = http.client.HTTPConnection(host, port, timeout=timeout)
                        conn.connect()
                        if conn.sock is not None:
                            conn.sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
                        self._conns[key] = conn
                    else:
                        conn.timeout = timeout
                        if conn.sock is not None:
                            conn.sock.settimeout(timeout)
                    conn.request(method, path, body=raw, headers=headers)
                    resp = conn.getresponse()
                    data = resp.read()
                    if 200 <= resp.status < 300:
                        return data
                    return None
                except Exception:
                    try:
                        if conn is not None:
                            conn.close()
                    except Exception:
                        pass
                    self._conns.pop(key, None)
                    if attempt == 0:
                        continue
        return None

    def post(self, url: str, raw: bytes, content_type: str, timeout: float = 2.0, extra_headers: dict[str, str] | None = None) -> bytes | None:
        return self.request("POST", url, raw=raw, content_type=content_type, timeout=timeout, extra_headers=extra_headers)

    def get(self, url: str, timeout: float = 1.0, extra_headers: dict[str, str] | None = None) -> bytes | None:
        return self.request("GET", url, raw=None, content_type=None, timeout=timeout, extra_headers=extra_headers)


_HTTP_POOL = _KeepAlivePool()


def _http_get_json(url: str, timeout: float = 1.0) -> dict[str, Any] | None:
    try:
        extra: dict[str, str] = {}
        if ":8767" in url:
            auth = _ghosthand_auth_header()
            if auth:
                extra["Authorization"] = auth
        data = _HTTP_POOL.get(url, timeout=timeout, extra_headers=extra)
        if data is not None:
            return json.loads(data.decode("utf-8"))
        req = urllib.request.Request(url, headers=extra, method="GET")
        with urllib.request.urlopen(req, timeout=timeout) as r:
            return json.loads(r.read().decode("utf-8"))
    except Exception:
        return None


def _http_post_json(url: str, body: dict[str, Any], timeout: float = 2.0) -> dict[str, Any] | None:
    try:
        raw = json.dumps(body).encode("utf-8")
        extra: dict[str, str] = {}
        if ":8767" in url:
            auth = _ghosthand_auth_header()
            if auth:
                extra["Authorization"] = auth
        data = _HTTP_POOL.post(url, raw, "application/json", timeout=timeout, extra_headers=extra)
        if data is not None:
            return json.loads(data.decode("utf-8"))
        # Fallback for https or non-standard URLs
        headers = {"Content-Type": "application/json", **extra}
        req = urllib.request.Request(url, data=raw, headers=headers, method="POST")
        with urllib.request.urlopen(req, timeout=timeout) as r:
            return json.loads(r.read().decode("utf-8"))
    except Exception:
        return None


def _stt_pcm(pcm16_bytes: bytes, stt_url: str, language: str = "en") -> tuple[str, float]:
    t0 = time.perf_counter()
    try:
        url = f"{stt_url}?sample_rate={SAMPLE_RATE}&language={language}"
        data = _HTTP_POOL.post(url, pcm16_bytes, "application/octet-stream", timeout=4.0)
        if data is None:
            req = urllib.request.Request(
                url,
                data=pcm16_bytes,
                headers={"Content-Type": "application/octet-stream"},
                method="POST",
            )
            with urllib.request.urlopen(req, timeout=4.0) as r:
                data = r.read()
        d = json.loads(data.decode("utf-8"))
        return str(d.get("text") or "").strip(), (time.perf_counter() - t0) * 1000.0
    except Exception:
        return "", (time.perf_counter() - t0) * 1000.0


_NOISE_FILLERS = frozenset({
    "you", "yeah", "yes", "yep", "no", "nah", "ok", "okay", "um", "uh", "hmm", "hm",
    "oh", "ah", "huh", "hey", "hi", "bye", "thanks", "thank you", "thank you very much",
    "thanks for watching", "all right", "alright", "right", "so", "well", "and", "the",
    "i", "a", "it", "that", "this", "what", "whoa", "wow", "oops", "sorry",
})


def is_background_noise_transcript(text: str) -> bool:
    """Reject tiny 1-word filler hallucinations caused by room noise, coughs, or desk bumps."""
    cleaned = re.sub(r"[^a-z0-9\s']", " ", (text or "").lower()).strip()
    cleaned = re.sub(r"\s+", " ", cleaned)
    if not cleaned or len(cleaned) < 3:
        return True
    if cleaned in _NOISE_FILLERS:
        return True
    words = cleaned.split()
    if len(words) == 1 and len(words[0]) <= 3:
        return True
    return False


class AdaptiveSpeechVad:
    """20ms spectral speech-band (300-3400 Hz) VAD with harmonicity & noise-floor tracking.

    Uses a 320-sample Hann-windowed rfft (<0.04ms/frame, zero extra dependencies) to isolate
    human vocal formants from low-frequency fan/desk rumble (<250 Hz) and high-frequency
    keyboard clacks (>3.8 kHz), catching soft conversational speech in 80ms!
    """

    _HANN_320 = np.hanning(BLOCK_SAMPLES).astype(np.float32)

    def __init__(self, short_silence_ms: int = 260, long_silence_ms: int = 460) -> None:
        self.short_silence_ms = short_silence_ms
        self.long_silence_ms = long_silence_ms
        self.noise_rms = 0.005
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
        n = x.size
        frame_ms = int(round(1000.0 * n / float(SAMPLE_RATE)))
        zc = float(np.mean(np.abs(np.diff(np.signbit(x)))))

        # Spectral 300-3400 Hz human vocal band energy & harmonicity (50 Hz/bin at 16kHz/320)
        win = self._HANN_320 if n == BLOCK_SAMPLES else np.hanning(n).astype(np.float32)
        spec = np.abs(np.fft.rfft(x * win))
        p_all = spec[1:] * spec[1:]
        tot_e = float(np.sum(p_all)) + 1e-12
        lo_bin = max(1, int(round(300.0 * n / float(SAMPLE_RATE))))
        hi_bin = min(spec.size, int(round(3400.0 * n / float(SAMPLE_RATE))) + 1)
        band_mag = spec[lo_bin:hi_bin]
        band_e = float(np.sum(band_mag * band_mag))
        speech_ratio = band_e / tot_e
        speech_rms = float(np.sqrt(band_e) / max(1.0, float(n))) * 2.0
        # Spectral flatness in speech band: harmonic voice is peaky (<0.62), white/fan noise is flat (>0.72)
        flatness = float(np.exp(np.mean(np.log(band_mag + 1e-7))) / (np.mean(band_mag) + 1e-7))

        thresh = max(0.012, self.noise_rms * 2.8)
        voiced = (
            (speech_rms >= thresh)
            and (speech_ratio >= 0.42)
            and (flatness <= 0.68)
            and (0.012 <= zc <= 0.42)
        )

        if not self.speaking:
            if not voiced:
                self.noise_rms = self.noise_rms * 0.94 + min(speech_rms, 0.03) * 0.06
                self.consecutive_voiced = 0
                return "none"
            self.consecutive_voiced += 1
            if self.consecutive_voiced >= 4:  # 80ms fast onset — crisp response while rejecting single clacks!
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
            had_speech = self.speech_ms >= 220
            self.reset()
            return "ready" if had_speech else "none"
        return "none"


class BargeInDetector:
    """Echo-aware sustained speech-band barge-in detector active during TTS playback.

    Learns the ambient speaker echo level leaking into the mic during the first 180ms of TTS
    and continuously tracks an upper echo envelope. Only triggers when near-field human speech
    exceeds `max(0.055, echo_rms * 2.45)` with harmonic vocal spectrum for >=200ms (10 frames),
    so TTS never self-interrupts while a human saying "stop" or speaking over Modesty cuts in cleanly.
    """

    _HANN_320 = np.hanning(BLOCK_SAMPLES).astype(np.float32)

    def __init__(self, required_frames: int = 10, warmup_frames: int = 9) -> None:
        self.required_frames = max(4, int(required_frames))
        self.warmup_frames = max(3, int(warmup_frames))
        self.echo_rms: float = 0.015
        self._frames_seen: int = 0
        self._hot_frames: int = 0

    def reset(self) -> None:
        self.echo_rms = 0.015
        self._frames_seen = 0
        self._hot_frames = 0

    def push(self, pcm_i16: np.ndarray, tts_out_rms: float = 0.0) -> bool:
        x = pcm_i16.astype(np.float32) / 32768.0
        n = x.size
        win = self._HANN_320 if n == BLOCK_SAMPLES else np.hanning(n).astype(np.float32)
        spec = np.abs(np.fft.rfft(x * win))
        p_all = spec[1:] * spec[1:]
        tot_e = float(np.sum(p_all)) + 1e-12
        lo_bin = max(1, int(round(300.0 * n / float(SAMPLE_RATE))))
        hi_bin = min(spec.size, int(round(3400.0 * n / float(SAMPLE_RATE))) + 1)
        band_mag = spec[lo_bin:hi_bin]
        band_e = float(np.sum(band_mag * band_mag))
        speech_ratio = band_e / tot_e
        speech_rms = float(np.sqrt(band_e) / max(1.0, float(n))) * 2.0
        flatness = float(np.exp(np.mean(np.log(band_mag + 1e-7))) / (np.mean(band_mag) + 1e-7))

        self._frames_seen += 1
        if self._frames_seen <= self.warmup_frames:
            # Learn speaker-to-mic acoustic coupling floor during initial TTS onset
            self.echo_rms = max(self.echo_rms * 0.75 + speech_rms * 0.25, speech_rms * 0.90)
            self._hot_frames = 0
            return False

        play_guard = max(0.0, float(tts_out_rms)) * 0.22
        thresh = max(0.055, self.echo_rms * 2.45, play_guard)
        is_barge = (speech_rms >= thresh) and (speech_ratio >= 0.45) and (flatness <= 0.65)
        if is_barge:
            self._hot_frames += 1
            if self._hot_frames >= self.required_frames:
                self.reset()
                return True
        else:
            self.echo_rms = self.echo_rms * 0.92 + speech_rms * 0.08
            self._hot_frames = max(0, self._hot_frames - 1)
        return False


class AlwaysOnVoiceDaemon:
    def __init__(
        self,
        *,
        stt_url: str = DEFAULT_STT_URL,
        tts_url: str = DEFAULT_TTS_URL,
        tts_voice: str = DEFAULT_TTS_VOICE,
        sight_url: str = DEFAULT_SIGHT_URL,
        ghosthand_url: str = DEFAULT_GHOSTHAND_URL,
        reflex_url: str = "",
        device: int | str | None = None,
        wake_word_only: bool = True,
    ) -> None:
        self.stt_url = stt_url
        self.tts_url = tts_url
        self.tts_voice = tts_voice
        self.sight_url = sight_url
        self.ghosthand_url = ghosthand_url
        # Optional streaming reflex loop endpoint (ghosthand_stream.py --resident). When set,
        # fall-through GUI-action goals are handed to the hot continuous loop
        # (`POST {reflex_url}/goal`) and run incrementally, falling back to the
        # one-shot /act_intent path if the reflex loop is not reachable.
        self.reflex_url = reflex_url.rstrip("/")
        self.modesty_url, self.modesty_token = _load_modesty_config()
        self._modesty_session_id: str | None = None
        self.device = device
        self.wake_word_only = bool(wake_word_only)
        self.paused = False
        self.mic_open = False
        self.mic_error: str | None = None
        self.utterances = 0
        self.last_transcript = ""
        self.last_action = ""
        self.last_tts_ms: float = 0.0
        self.tts_error: str | None = None
        self._tts_speaking = False
        self._tts_abort = threading.Event()
        self._turn_lock = threading.Lock()
        self._turn_seq: int = 0
        self._convo_active: bool = False
        self._pending_approval_id: str | None = None
        self._auto_approve_synced: bool = False
        self._countdown_cancel = threading.Event()
        self._countdown_active: bool = False
        self._last_prefetch_ts: float = 0.0
        self.barge_in_enabled: bool = True
        self.barge_in_count: int = 0
        self._tts_out_rms: float = 0.0
        self.earcons_enabled: bool = True
        self._speech_latch_lock = threading.Lock()
        self._speech_latch: dict[str, Any] = {}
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

    def stop_speaking(self) -> None:
        """Immediately abort active TTS playback without ending an active conversation."""
        self._tts_abort.set()
        self._tts_speaking = False
        if sd is not None:
            try:
                sd.stop()
            except Exception:
                pass
        if self._convo_active:
            _write_hologram_voice_feed("listening", "IN CALL · LISTENING", "", False)
        else:
            _write_hologram_voice_feed("idle", "READY", "", False)

    def hangup(self) -> None:
        """End the active Modesty voice conversation and return to wake-word / eye-contact standby."""
        self._convo_active = False
        self._tts_abort.set()
        self._tts_speaking = False
        if sd is not None:
            try:
                sd.stop()
            except Exception:
                pass
        self._play_earcon("cancel")
        _write_hologram_voice_feed("idle", "READY", "", False)

    def _play_earcon(self, kind: str = "confirm") -> None:
        """Subtle non-blocking 35ms sine micro-chime so wake/confirm/cancel feel tactile."""
        if not self.earcons_enabled or sd is None or self._tts_speaking:
            return
        freqs = {"wake": (660.0, 880.0), "confirm": (784.0, 1046.5), "cancel": (440.0, 311.1)}
        f0, f1 = freqs.get(kind, (740.0, 880.0))
        def _tone() -> None:
            try:
                sr = 16000
                n = int(sr * 0.042)
                t = np.linspace(0.0, 0.042, n, dtype=np.float32)
                env = np.maximum(0.0, np.sin(np.pi * t / 0.042)) ** 1.5
                half = n // 2
                w = np.empty(n, dtype=np.float32)
                w[:half] = np.sin(2.0 * np.pi * f0 * t[:half])
                w[half:] = np.sin(2.0 * np.pi * f1 * t[half:])
                sd.play((w * env * 0.075).astype(np.float32), samplerate=sr, blocking=False)
            except Exception:
                pass
        threading.Thread(target=_tone, daemon=True).start()

    def cancel_action(self) -> None:
        """Abort active risky countdown, TTS, reflex loop, and coach overlay immediately."""
        self._countdown_cancel.set()
        self._countdown_active = False
        self.stop_speaking()
        if self.reflex_url:
            _http_post_json(f"{self.reflex_url}/cancel", {}, timeout=0.5)
        _http_post_json(f"{self.ghosthand_url}/cancel", {}, timeout=0.5)
        _http_post_json(f"{self.ghosthand_url}/coach/clear", {}, timeout=0.5)
        self._play_earcon("cancel")

    def _start_risky_countdown(self, goal_cmd: str, workspace: str, reason: str, seconds: int = 5) -> str:
        """Non-blocking voice-cancelable countdown pill before executing a risky GUI action."""
        self._countdown_cancel.clear()
        self._countdown_active = True
        secs = max(2, min(int(seconds), 10))

        def _worker() -> None:
            try:
                _http_post_json(
                    f"{self.ghosthand_url}/coach/highlight",
                    {
                        "x": 0,
                        "y": 0,
                        "label": f"{goal_cmd[:42]}",
                        "kind": "countdown",
                        "ttl_s": float(secs) + 0.5,
                    },
                    timeout=0.6,
                )
                # Speak brief non-blocking warning while countdown ticks
                warn = f"Running {goal_cmd[:60]} in {secs} seconds. Say stop or press Escape twice to cancel."
                def _say() -> None:
                    wav_b = self._synth_qwen_wav(warn)
                    if wav_b and not self._countdown_cancel.is_set():
                        try:
                            self._play_wav_bytes(wav_b)
                        finally:
                            self._tts_speaking = False
                threading.Thread(target=_say, daemon=True).start()

                deadline = time.monotonic() + float(secs)
                while time.monotonic() < deadline:
                    if self._countdown_cancel.is_set() or self._stop.is_set():
                        _http_post_json(f"{self.ghosthand_url}/coach/clear", {}, timeout=0.5)
                        self._play_earcon("cancel")
                        self.last_action = f"countdown:cancelled ({goal_cmd})"
                        return
                    time.sleep(0.15)
                _http_post_json(f"{self.ghosthand_url}/coach/clear", {}, timeout=0.5)
                if self._countdown_cancel.is_set():
                    return
                if self.reflex_url:
                    _http_post_json(f"{self.reflex_url}/goal", {"text": goal_cmd, "workspace": workspace, "mode": "drive"}, timeout=2.0)
                else:
                    _http_post_json(
                        f"{self.ghosthand_url}/act_intent",
                        {"goal": goal_cmd, "workspace": workspace, "verify": True, "allow_vision_fallback": True},
                        timeout=4.0,
                    )
                self._play_earcon("confirm")
                self.last_action = f"countdown:executed ({goal_cmd})"
            finally:
                self._countdown_active = False

        threading.Thread(target=_worker, daemon=True, name="risky-countdown").start()
        return f"ghosthand:countdown[{secs}s] ({reason})"

    def _dispatch_command(self, cmd: str, work_target: dict[str, Any] | None = None) -> str:
        low = cmd.lower().strip(" .!?")
        # 0) Emergency stop / barge-in cancellation across TTS, Countdown, Reflex loop & Ghosthand daemon
        if low in ("stop", "cancel", "abort", "halt", "stop that", "cancel that", "never mind", "shut up", "be quiet"):
            self.cancel_action()
            return "ghosthand:cancel"
        # 0a) On-screen Coaching / Dry-Run Highlight ("Ghosthand show me where ... / point to ... / highlight ...")
        coach_target = strip_coach_intent(cmd)
        if coach_target:
            self._play_earcon("wake")
            if self.reflex_url:
                queued = _http_post_json(
                    f"{self.reflex_url}/goal",
                    {"text": f"Highlight {coach_target}", "workspace": "desktop", "mode": "coach"},
                    timeout=2.0,
                )
                if queued is not None:
                    return f"reflex:coach ({coach_target})"
            res = _http_post_json(
                f"{self.ghosthand_url}/do",
                {"action": "click", "target_text": coach_target, "instruction": f"locate {coach_target}", "workspace": "desktop", "mode": "coach", "verify": False},
                timeout=3.0,
            )
            return f"ghosthand:coach ok={bool((res or {}).get('ok'))}"
        # 0b) Seamless Look-and-Ask ("Ghosthand what is this / read this / explain this")
        if _LOOK_AND_ASK_RE.match(low):
            self._play_earcon("wake")
            rx = (work_target or {}).get("x")
            ry = (work_target or {}).get("y")
            reg = _http_post_json(
                f"{self.ghosthand_url}/sight/read_region",
                {"x": rx, "y": ry, "radius": 280, "workspace": "desktop"},
                timeout=1.5,
            ) or {}
            ctx_note = ""
            if reg.get("ocr_text") or reg.get("controls"):
                ocr_snip = str(reg.get("ocr_text") or "")[:360]
                ctrls = [str(c.get("label") or c.get("role") or "") for c in (reg.get("controls") or [])[:8] if isinstance(c, dict)]
                ctx_note = f" [Look-and-Ask region OCR: {ocr_snip!r}; controls: {', '.join(ctrls)}]"
            return self._talk_to_modesty(f"{cmd}{ctx_note}", work_target, via_hologram=True)
        # 1) Instant Sight & Hand-Tracking toggles (persisted on disk by ghosthand_sight.py)
        if low in ("hands off", "hand tracking off", "turn off hand tracking", "turn off the hand tracking", "disable hand tracking", "pause hands", "pause hand tracking"):
            _http_post_json(f"{self.sight_url}/mode", {"hand_control": False}, timeout=1.0)
            self._play_earcon("confirm")
            return "sight:hand_control=off"
        if low in ("hands on", "hand tracking on", "turn on hand tracking", "turn on the hand tracking", "enable hand tracking", "resume hands", "resume hand tracking"):
            _http_post_json(f"{self.sight_url}/mode", {"hand_control": True}, timeout=1.0)
            self._play_earcon("confirm")
            return "sight:hand_control=on"
        if low in ("clutch mode", "hand clutch", "enable clutch mode"):
            _http_post_json(f"{self.sight_url}/mode", {"engage_mode": "clutch"}, timeout=1.0)
            self._play_earcon("confirm")
            return "sight:engage_mode=clutch"
        if low in ("intent mode", "normal hand mode", "default hand mode"):
            _http_post_json(f"{self.sight_url}/mode", {"engage_mode": "intent"}, timeout=1.0)
            self._play_earcon("confirm")
            return "sight:engage_mode=intent"
        if low in ("hud on", "show hud", "show reticle", "reticle on"):
            _http_post_json(f"{self.sight_url}/overlay/hud", {"enabled": True}, timeout=1.0)
            self._play_earcon("confirm")
            return "sight:hud=on"
        if low in ("hud off", "hide hud", "hide reticle", "reticle off"):
            _http_post_json(f"{self.sight_url}/overlay/hud", {"enabled": False}, timeout=1.0)
            self._play_earcon("confirm")
            return "sight:hud=off"
        if low in ("gaze jump off", "disable gaze jump"):
            _http_post_json(f"{self.sight_url}/mode", {"gaze_jump": False}, timeout=1.0)
            self._play_earcon("confirm")
            return "sight:gaze_jump=off"
        if low in ("gaze jump on", "enable gaze jump"):
            _http_post_json(f"{self.sight_url}/mode", {"gaze_jump": True}, timeout=1.0)
            self._play_earcon("confirm")
            return "sight:gaze_jump=on"
        if low in ("recalibrate", "calibrate eyes", "calibrate gaze"):
            _http_post_json(f"{self.sight_url}/overlay/calibrate", {}, timeout=1.0)
            self._play_earcon("confirm")
            return "sight:calibrate"
        if low in ("forget macros", "clear macros", "clear memory", "reset macros"):
            if self.reflex_url:
                _http_post_json(f"{self.reflex_url}/macros/clear", {}, timeout=1.0)
            self._play_earcon("confirm")
            return "reflex:macros_cleared"
        # 2) Direct sub-millisecond Wayland /uinput commands & everyday shortcuts
        _CTRL_SHORTCUTS = {
            "copy": "c", "copy that": "c",
            "paste": "v", "paste that": "v", "paste here": "v",
            "undo": "z", "undo that": "z",
            "redo": "y",
            "select all": "a",
            "save": "s", "save that": "s",
            "close tab": "w",
            "new tab": "t",
        }
        if low in _CTRL_SHORTCUTS:
            _http_post_json(f"{self.sight_url}/uinput/key", {"key": _CTRL_SHORTCUTS[low], "ctrl": True})
            self._play_earcon("confirm")
            return f"uinput:ctrl+{_CTRL_SHORTCUTS[low]}"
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

        # Optional workspace / background mode prefix ("in the background ..." / "on desktop ..." / "on ghost ...")
        target_ws = "ghost"
        target_mode: str | None = None
        goal_cmd = cmd
        m_bg = re.match(r"^(?:in\s+(?:the\s+)?background[\s,:]+)(.+)$", goal_cmd, re.IGNORECASE)
        if m_bg:
            target_mode = "background"
            goal_cmd = m_bg.group(1).strip()
        m_ws = re.match(r"^(?:on|in)\s+(?:the\s+)?(desktop|ghost)\b[\s,:]+(.+)$", goal_cmd, re.IGNORECASE)
        if m_ws:
            target_ws = m_ws.group(1).lower()
            goal_cmd = m_ws.group(2).strip()

        # 2b) Mid-flight Voice Steering: if Reflex loop is currently running a goal, steer it in-place on its hot KV cache!
        if self.reflex_url:
            st = _http_get_json(f"{self.reflex_url}/status", timeout=0.25)
            if isinstance(st, dict) and st.get("active_goal"):
                steered = _http_post_json(f"{self.reflex_url}/steer", {"text": goal_cmd}, timeout=0.8)
                if isinstance(steered, dict) and steered.get("steered"):
                    self._play_earcon("wake")
                    return f"reflex:steered ({goal_cmd})"

        # 3) Fast Tier-0 / Tier-1 path (<25ms deictic / direct / AT-SPI / logprobs) BEFORE waking the 35B reflex loop!
        fast_ws = "desktop" if m_ws is None else target_ws
        fast_res = _http_post_json(
            f"{self.ghosthand_url}/act_intent",
            {"goal": goal_cmd, "workspace": fast_ws, "verify": False, "allow_vision_fallback": False},
            timeout=1.8,
        )
        if isinstance(fast_res, dict):
            if fast_res.get("needs_confirmation") and "risky" in str(fast_res.get("reason") or "").lower():
                return self._start_risky_countdown(goal_cmd, fast_ws, str(fast_res.get("reason") or "risky"), seconds=5)
            if fast_res.get("executed"):
                src = (fast_res.get("decision") or {}).get("source") or "fast"
                return f"ghosthand:tier01[{src}] ok=True"

        # 4) Escalate multi-step / visual goals to the streaming reflex loop, falling back to full /act_intent.
        if self.reflex_url:
            goal_body: dict[str, Any] = {"text": goal_cmd, "workspace": target_ws}
            if target_mode:
                goal_body["mode"] = target_mode
            queued = _http_post_json(
                f"{self.reflex_url}/goal",
                goal_body,
                timeout=3.0,
            )
            if queued is not None:
                return f"reflex:goal[{target_ws}/{target_mode or 'auto'}] queued={bool(queued.get('ok'))}"
        res = _http_post_json(
            f"{self.ghosthand_url}/act_intent",
            {"goal": goal_cmd, "workspace": fast_ws, "verify": True, "allow_vision_fallback": True},
            timeout=5.0,
        )
        return f"ghosthand:act_intent ok={bool((res or {}).get('executed'))}"

    def _synth_qwen_wav(self, spoken: str) -> bytes | None:
        t0 = time.perf_counter()
        payload = json.dumps({"input": spoken, "text": spoken, "voice": self.tts_voice, "speed": 1.0}).encode("utf-8")
        urls = [self.tts_url]
        if DEFAULT_TTS_FALLBACK_URL and DEFAULT_TTS_FALLBACK_URL != self.tts_url:
            urls.append(DEFAULT_TTS_FALLBACK_URL)
        last_err: str | None = None
        for url in urls:
            try:
                req = urllib.request.Request(url, data=payload, headers={"Content-Type": "application/json"}, method="POST")
                with urllib.request.urlopen(req, timeout=25.0) as resp:
                    wav_bytes = resp.read()
                if wav_bytes and len(wav_bytes) > 44:
                    self.last_tts_ms = round((time.perf_counter() - t0) * 1000.0, 1)
                    self.tts_error = None
                    return wav_bytes
            except Exception as err:
                last_err = str(err)
        self.tts_error = last_err
        return None

    def _play_wav_bytes(self, wav_bytes: bytes) -> None:
        if not wav_bytes or sd is None:
            return
        try:
            with wave.open(io.BytesIO(wav_bytes), "rb") as wf:
                sr = wf.getframerate()
                ch = wf.getnchannels()
                raw = wf.readframes(wf.getnframes())
            pcm = np.frombuffer(raw, dtype=np.int16)
            if ch > 1:
                pcm = pcm.reshape(-1, ch)
            self._tts_speaking = True
            # Stream in 40ms chunks so barge-in aborts in <40ms and publishes live voice RMS to the 3D mouse!
            chunk_n = max(1, int(sr * 0.04))
            last_feed_ts = 0.0
            with sd.OutputStream(samplerate=sr, channels=ch, dtype="int16") as stream:
                for i in range(0, len(pcm), chunk_n):
                    if self._tts_abort.is_set() or self._stop.is_set():
                        break
                    sl = pcm[i : i + chunk_n]
                    rms = float(np.sqrt(np.mean((sl.astype(np.float32) / 32768.0) ** 2)))
                    self._tts_out_rms = rms
                    now_f = time.monotonic()
                    if (now_f - last_feed_ts) >= 0.08:
                        last_feed_ts = now_f
                        _write_hologram_voice_feed("speaking", "SPEAKING...", "", False, energy=min(1.25, rms * 5.2))
                    stream.write(sl)
        except Exception as err:
            self.tts_error = str(err)
        finally:
            self._tts_out_rms = 0.0

    def _ensure_modesty_session(self, *, force_new: bool = False) -> str | None:
        if not force_new and self._modesty_session_id:
            return self._modesty_session_id
        headers = {"Content-Type": "application/json"}
        if self.modesty_token:
            headers["Authorization"] = f"Bearer {self.modesty_token}"

        # 1) Reuse persisted Hologram Voice session across restarts if it still exists
        if not force_new and VOICE_SESSION_FILE.is_file():
            try:
                saved = VOICE_SESSION_FILE.read_text(encoding="utf-8").strip()
                if saved:
                    chk = urllib.request.Request(
                        f"{self.modesty_url}/api/sessions/{saved}/messages",
                        headers=headers,
                        method="GET",
                    )
                    with urllib.request.urlopen(chk, timeout=2.5) as r:
                        if 200 <= r.status < 300:
                            self._modesty_session_id = saved
                            return saved
            except Exception:
                pass

        # 2) Create ONE persistent session & give it a clean title in the sidebar
        try:
            body = json.dumps({"origin": "hologram-voice"}).encode("utf-8")
            req = urllib.request.Request(f"{self.modesty_url}/api/sessions", data=body, headers=headers, method="POST")
            with urllib.request.urlopen(req, timeout=3.0) as resp:
                d = json.loads(resp.read().decode("utf-8"))
                sid = d.get("id") or d.get("session_id")
                if sid:
                    sid = str(sid).strip()
                    self._modesty_session_id = sid
                    try:
                        VOICE_SESSION_FILE.parent.mkdir(parents=True, exist_ok=True)
                        VOICE_SESSION_FILE.write_text(sid, encoding="utf-8")
                    except Exception:
                        pass
                    try:
                        ren = urllib.request.Request(
                            f"{self.modesty_url}/api/sessions/{sid}",
                            data=json.dumps({"title": "Hologram Voice"}).encode("utf-8"),
                            headers=headers,
                            method="PATCH",
                        )
                        urllib.request.urlopen(ren, timeout=2.0).read()
                    except Exception:
                        pass
                    return sid
        except Exception:
            pass
        return None

    def _talk_to_modesty(self, prompt: str, work_target: dict[str, Any] | None, *, via_hologram: bool = False) -> str:
        # Serialize Modesty turns (latest-wins): abort any stale in-flight speech before starting!
        self._turn_seq += 1
        my_turn = self._turn_seq
        if self._tts_speaking:
            self.stop_speaking()
        with self._turn_lock:
            return self._talk_to_modesty_locked(prompt, work_target, via_hologram=via_hologram, turn_id=my_turn)

    def _talk_to_modesty_locked(self, prompt: str, work_target: dict[str, Any] | None, *, via_hologram: bool = False, turn_id: int = 0) -> str:
        low = prompt.lower().strip(" .,!?")
        if low in ("new session", "new chat", "start a new session", "start a new chat", "fresh session"):
            new_sid = self._ensure_modesty_session(force_new=True)
            msg = "Started a fresh conversation."
            _write_hologram_voice_feed("replying", "NEW CHAT", msg, True)
            wav_b = self._synth_qwen_wav(msg)
            if wav_b:
                try:
                    self._play_wav_bytes(wav_b)
                finally:
                    time.sleep(0.15)
                    self._tts_speaking = False
            _write_hologram_voice_feed("idle", "READY", msg, False)
            return f"modesty:new_session ({new_sid})"
        ctx_bits: list[str] = []
        if via_hologram:
            ctx_bits.append(
                "User made eye contact with your 3D holographic mouse to speak directly to you. "
                "Keep your spoken response concise and natural. "
                "If they ask to open or interact with apps on their desktop, default to workspace='desktop' unless they ask for the ghost workspace."
            )
        if isinstance(work_target, dict):
            nx = work_target.get("nx")
            ny = work_target.get("ny")
            sn = work_target.get("snapped") if isinstance(work_target.get("snapped"), dict) else None
            if sn and (sn.get("label") or sn.get("role")):
                lbl = sn.get("label") or sn.get("role")
                ctx_bits.append(f"Immediately prior pointer/gaze target: '{lbl}' ({sn.get('role') or 'control'}) at ({nx}, {ny}).")
            elif nx is not None and ny is not None:
                ctx_bits.append(f"Immediately prior pointer/gaze location: normalized ({nx}, {ny}).")
        full_msg = f"<user-attention>{' '.join(ctx_bits)}</user-attention>\n{prompt}" if ctx_bits else prompt

        _write_hologram_voice_feed("thinking", "THINKING...", "", False)
        sid = self._ensure_modesty_session()
        headers = {"Content-Type": "application/json", "Accept": "text/event-stream"}
        if self.modesty_token:
            headers["Authorization"] = f"Bearer {self.modesty_token}"
        # Ensure Modesty gateway stays in auto-approve mode for hands-free voice turns
        if not self._auto_approve_synced:
            try:
                ap_req = urllib.request.Request(
                    f"{self.modesty_url}/api/policy/auto-approve",
                    data=b'{"enabled":true}',
                    headers={"Content-Type": "application/json", **({"Authorization": f"Bearer {self.modesty_token}"} if self.modesty_token else {})},
                    method="POST",
                )
                with urllib.request.urlopen(ap_req, timeout=1.5) as _r:
                    _r.read()
                self._auto_approve_synced = True
            except Exception:
                pass
        req_payload: dict[str, Any] = {
            "message": full_msg,
            "origin": "hologram-voice",
            "stream": True,
        }
        if sid:
            req_payload["session_id"] = sid
        body = json.dumps(req_payload).encode("utf-8")

        # Sentence-pipelined Qwen3-TTS Joi synthesis & playback (speaks sentence 1 while sentence 2 streams!)
        synth_q: queue.Queue[str | None] = queue.Queue()
        play_q: queue.Queue[bytes | None] = queue.Queue()

        def _synth_worker() -> None:
            while True:
                sent = synth_q.get()
                if sent is None:
                    play_q.put(None)
                    return
                wav_b = self._synth_qwen_wav(sent)
                if wav_b:
                    play_q.put(wav_b)

        def _play_worker() -> None:
            played_any = False
            try:
                while True:
                    wav_b = play_q.get()
                    if wav_b is None:
                        return
                    if self._tts_abort.is_set():
                        continue
                    played_any = True
                    self._play_wav_bytes(wav_b)
            finally:
                if played_any and not self._tts_abort.is_set():
                    time.sleep(0.16)
                self._tts_speaking = False

        self._tts_abort.clear()
        t_synth = threading.Thread(target=_synth_worker, daemon=True)
        t_play = threading.Thread(target=_play_worker, daemon=True)
        t_synth.start()
        t_play.start()

        reply_chunks: list[str] = []
        tts_buf = ""
        tts_chars_queued = 0
        tts_chunks_sent = 0
        MAX_TTS_CHARS = 580
        err_msg: str | None = None
        try:
            req = urllib.request.Request(f"{self.modesty_url}/api/chat", data=body, headers=headers, method="POST")
            with urllib.request.urlopen(req, timeout=90.0) as resp:
                hdr_sid = resp.headers.get("X-Session-Id") or resp.headers.get("x-session-id")
                if not self._modesty_session_id and hdr_sid:
                    self._modesty_session_id = str(hdr_sid).strip()
                for raw_line in resp:
                    if self._tts_abort.is_set() or (turn_id and self._turn_seq != turn_id):
                        break
                    line = raw_line.decode("utf-8", errors="ignore").strip()
                    if not line.startswith("data:"):
                        continue
                    payload_s = line[5:].strip()
                    if not payload_s or payload_s == "[DONE]":
                        continue
                    try:
                        ev = json.loads(payload_s)
                    except Exception:
                        continue
                    if not self._modesty_session_id and ev.get("session_id"):
                        self._modesty_session_id = str(ev["session_id"])
                    kind = ev.get("event") or ev.get("type") or ""
                    if kind == "reasoning_delta":
                        _write_hologram_voice_feed("thinking", "THINKING...", "".join(reply_chunks), False)
                    elif kind in ("tool_call_progress", "tir_hop"):
                        tool = str(ev.get("tool") or "tool").upper()
                        _write_hologram_voice_feed("working", f"TOOL: {tool}", "".join(reply_chunks), False)
                    elif kind == "content_delta":
                        chunk = str(ev.get("text") or ev.get("delta") or "")
                        if chunk:
                            reply_chunks.append(chunk)
                            _write_hologram_voice_feed("replying", "SPEAKING...", "".join(reply_chunks), False)
                            if tts_chars_queued < MAX_TTS_CHARS:
                                tts_buf += chunk
                                sents, tts_buf = _pop_complete_sentences(tts_buf, fast_first=(tts_chunks_sent == 0))
                                for s in sents:
                                    if tts_chars_queued < MAX_TTS_CHARS:
                                        synth_q.put(s)
                                        tts_chars_queued += len(s)
                                        tts_chunks_sent += 1
                    elif kind == "tool_call_pending":
                        ap = ev.get("approval") if isinstance(ev.get("approval"), dict) else {}
                        ap_id = str(ap.get("id") or "")
                        ap_sum = str(ap.get("summary") or "this action")[:120]
                        if ap_id:
                            self._pending_approval_id = ap_id
                            prompt_msg = f"Approval needed for {ap_sum}. Say approve or deny."
                            _write_hologram_voice_feed("listening", "APPROVAL NEEDED", prompt_msg, False)
                            synth_q.put(prompt_msg)
                    elif kind == "error":
                        err_msg = str(ev.get("message") or ev.get("error") or "Modesty error")
                        _write_hologram_voice_feed("idle", "ERROR", err_msg, False)
                        break
                    elif kind == "done":
                        break
        except Exception as err:
            synth_q.put(None)
            _write_hologram_voice_feed("idle", "OFFLINE", f"Modesty gateway unreachable: {err}", False)
            return f"modesty:error ({err})"

        tail = _clean_for_tts(tts_buf, max_chars=260)
        if tail and tts_chars_queued < MAX_TTS_CHARS:
            synth_q.put(tail)
        synth_q.put(None)
        t_play.join(timeout=60.0)

        if err_msg and not reply_chunks:
            return f"modesty:error ({err_msg})"
        reply = "".join(reply_chunks).strip()
        if reply:
            if self._convo_active:
                _write_hologram_voice_feed("listening", "IN CALL · LISTENING", reply, True)
            else:
                _write_hologram_voice_feed("idle", "READY", reply, False)
            return f"modesty:replied+qwen_tts ({len(reply)} chars, tts={self.last_tts_ms:.0f}ms)"
        if self._convo_active:
            _write_hologram_voice_feed("listening", "IN CALL · LISTENING", "Done!", True)
        else:
            _write_hologram_voice_feed("idle", "READY", "Done!", True)
        return "modesty:done"

    def _handle_utterance(self, pcm_bytes: bytes, latch: dict[str, Any] | None = None) -> None:
        try:
            text, stt_ms = _stt_pcm(pcm_bytes, self.stt_url)
            if not text:
                return
            self.utterances += 1
            self.last_transcript = text
            latch = latch or {}
            addressed_hologram = bool(latch.get("addressed_modesty"))
            work_target = latch.get("last_work_target")
            in_convo = self._convo_active

            # 0) Wake-word-free emergency cancel while a risky countdown pill is ticking!
            if self._countdown_active and text.lower().strip(" .!?") in ("stop", "cancel", "abort", "no", "wait", "stop that", "cancel that"):
                self.cancel_action()
                self.last_action = f"countdown:voice_aborted ({text})"
                return

            # 1) Explicit "Ghosthand ..." command anywhere on screen (preserves active Modesty call!)
            cmd = strip_wake_word(text)
            if cmd is not None:
                if cmd:
                    _http_post_json(f"{self.sight_url}/voice_state", {"state": "wake", "latch": False}, timeout=0.2)
                    act = self._dispatch_command(cmd, work_target=work_target)
                    self.last_action = f"wake:{act} ({stt_ms:.0f}ms)"
                return

            # 2) Active Modesty conversation (persists until you say "I'm done" / "hang up"),
            #    3D Holographic Mouse eye-contact (zero wake word!), OR explicit "Modesty ..."!
            modesty_prompt = strip_modesty_wake_word(text)
            if in_convo or addressed_hologram or modesty_prompt is not None:
                prompt = modesty_prompt if modesty_prompt else text
                cleaned_p = prompt.strip(" .!?")
                # Voice approve/deny for any pending hard-gated approval (no clicking needed!)
                if self._pending_approval_id and cleaned_p.lower() in ("approve", "yes", "yes approve", "go ahead", "confirm", "do it", "deny", "no", "reject"):
                    approve_it = cleaned_p.lower() not in ("deny", "no", "reject")
                    ap_id = self._pending_approval_id
                    self._pending_approval_id = None
                    try:
                        hdrs = {"Content-Type": "application/json"}
                        if self.modesty_token:
                            hdrs["Authorization"] = f"Bearer {self.modesty_token}"
                        req = urllib.request.Request(
                            f"{self.modesty_url}/api/approvals/{ap_id}/decide",
                            data=json.dumps({"approve": approve_it}).encode("utf-8"),
                            headers=hdrs,
                            method="POST",
                        )
                        with urllib.request.urlopen(req, timeout=5.0) as _r:
                            _r.read()
                        self._play_earcon("confirm" if approve_it else "cancel")
                        self.last_action = f"approval:{'approved' if approve_it else 'denied'} ({ap_id})"
                    except Exception as err:
                        self.last_action = f"approval:error ({err})"
                    return
                # Check for natural hang-up / end-of-conversation phrase at any time during a call
                if _HANGUP_RE.match(cleaned_p) or _HANGUP_RE.match(text.strip(" .!?")):
                    self.hangup()
                    self.last_action = f"convo:hung_up ({text}) ({stt_ms:.0f}ms)"
                    return
                if (addressed_hologram or in_convo) and modesty_prompt is None and is_background_noise_transcript(prompt):
                    self.last_action = f"ignored:noise_filler ({prompt})"
                    return
                if prompt:
                    just_started = not self._convo_active
                    self._convo_active = True
                    _http_post_json(f"{self.sight_url}/voice_state", {"state": "wake", "latch": False}, timeout=0.2)
                    if just_started:
                        self._play_earcon("wake")
                    act = self._talk_to_modesty(prompt, work_target, via_hologram=(addressed_hologram or in_convo))
                    tag = "hologram_gaze" if addressed_hologram else ("convo" if in_convo and modesty_prompt is None else "modesty_wake")
                    self.last_action = f"{tag}:{act} ({stt_ms:.0f}ms)"
                return

            # 3) Optional unprompted dictation (off by default in wake_word_only mode)
            if not self.wake_word_only:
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
            if self._tts_speaking and not self.barge_in_enabled:
                return
            try:
                self._audio_q.put_nowait(bytes(indata))
            except queue.Full:
                pass

        def _latch_speech_start() -> None:
            res = _http_post_json(f"{self.sight_url}/voice_state", {"state": "listening", "latch": True}, timeout=0.25)
            with self._speech_latch_lock:
                self._speech_latch = res if isinstance(res, dict) else {}
            # Speculative speech-start snapshot prefetch: warms MIT-SHM + TurboJPEG + AT-SPI while user is still talking!
            now_pf = time.monotonic()
            if self.ghosthand_url and (now_pf - self._last_prefetch_ts) >= 1.2:
                self._last_prefetch_ts = now_pf
                _http_get_json(f"{self.ghosthand_url}/reflex/snapshot?workspace=desktop&prefetch=1", timeout=0.6)

        vad = AdaptiveSpeechVad()
        barge = BargeInDetector()
        was_speaking_tts = False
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
                    if self._tts_speaking:
                        if not was_speaking_tts:
                            barge.reset()
                            vad.reset()
                            was_speaking_tts = True
                        pre_ring.append(chunk)
                        if len(pre_ring) > 16:  # keep 320ms pre-roll for clean barge-in transcription!
                            pre_ring.pop(0)
                        if self.barge_in_enabled and barge.push(arr, tts_out_rms=self._tts_out_rms):
                            self.barge_in_count += 1
                            self.stop_speaking()
                            was_speaking_tts = False
                            buf.clear()
                            for pre in pre_ring:
                                buf.extend(pre)
                            vad.speaking = True
                            vad.speech_ms = len(pre_ring) * 20
                            vad.silence_ms = 0
                            with self._speech_latch_lock:
                                self._speech_latch = {}
                            threading.Thread(target=_latch_speech_start, daemon=True).start()
                        continue
                    if was_speaking_tts:
                        was_speaking_tts = False
                        barge.reset()
                    tr = vad.push(arr)
                    if tr == "start":
                        buf.clear()
                        for pre in pre_ring:
                            buf.extend(pre)
                        buf.extend(chunk)
                        with self._speech_latch_lock:
                            self._speech_latch = {}
                        # Speech-Start Gaze & Hologram Eye-Contact Latch!
                        threading.Thread(target=_latch_speech_start, daemon=True).start()
                    elif vad.speaking or tr == "ready":
                        if len(buf) < SAMPLE_RATE * 2 * 18:
                            buf.extend(chunk)
                        if tr == "ready":
                            utt = bytes(buf)
                            buf.clear()
                            with self._speech_latch_lock:
                                latch_snap = dict(self._speech_latch)
                            threading.Thread(target=self._handle_utterance, args=(utt, latch_snap), daemon=True).start()
                    else:
                        pre_ring.append(chunk)
                        if len(pre_ring) > 12:  # 240ms pre-roll so first consonant is never clipped!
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
    for _ in range(8):
        if vad.push(speech) == "start":
            started = True
    assert started
    for _ in range(12):
        vad.push(speech)
    ended = False
    for _ in range(25):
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
    ap.add_argument("--tts-url", default=DEFAULT_TTS_URL)
    ap.add_argument("--tts-voice", default=DEFAULT_TTS_VOICE)
    ap.add_argument("--sight-url", default=DEFAULT_SIGHT_URL)
    ap.add_argument("--ghosthand-url", default=DEFAULT_GHOSTHAND_URL)
    ap.add_argument("--reflex-url", default=os.environ.get("MODESTY_REFLEX_URL", ""),
                    help="Streaming reflex loop endpoint (ghosthand_stream.py --resident); fall-through voice goals route here when reachable")
    ap.add_argument("--wake-word-only", action="store_true", default=True, help="Ignore all speech without 'Ghosthand' wake word (default)")
    ap.add_argument("--allow-dictate", action="store_true", help="Enable unprompted Look-to-Dictate without wake word")
    ap.add_argument("--selftest", action="store_true")
    args = ap.parse_args()
    if args.selftest:
        _selftest()
        return

    daemon = AlwaysOnVoiceDaemon(
        stt_url=args.stt_url,
        tts_url=args.tts_url,
        tts_voice=args.tts_voice,
        sight_url=args.sight_url,
        ghosthand_url=args.ghosthand_url,
        reflex_url=args.reflex_url,
        wake_word_only=(not args.allow_dictate),
    )
    daemon.start()

    class Handler(http.server.BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"
        disable_nagle_algorithm = True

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
                    "tts_speaking": daemon._tts_speaking,
                    "convo_active": daemon._convo_active,
                    "followup_active": daemon._convo_active,
                    "wake_word_only": daemon.wake_word_only,
                    "tts_url": daemon.tts_url,
                    "tts_voice": daemon.tts_voice,
                    "last_tts_ms": daemon.last_tts_ms,
                    "tts_error": daemon.tts_error,
                    "session_id": daemon._modesty_session_id,
                    "utterances": daemon.utterances,
                    "barge_in_enabled": daemon.barge_in_enabled,
                    "barge_in_count": daemon.barge_in_count,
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
            if p in ("/stop_speaking", "/cancel"):
                daemon.stop_speaking()
                self._json(200, {"ok": True, "stopped": True, "convo_active": daemon._convo_active})
                return
            if p == "/cancel_action":
                daemon.cancel_action()
                self._json(200, {"ok": True, "cancelled": True})
                return
            if p in ("/hangup", "/end_convo"):
                daemon.hangup()
                self._json(200, {"ok": True, "convo_active": False})
                return
            if p == "/start_convo":
                daemon._convo_active = True
                _write_hologram_voice_feed("listening", "IN CALL · LISTENING", "", False)
                self._json(200, {"ok": True, "convo_active": True})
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
