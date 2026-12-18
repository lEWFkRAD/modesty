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
import io
import json
import os
import queue
import re
import signal
import socketserver
import threading
import time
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
    r"^\s*(?:(?:hey|ok|okay|yo)[\s,]+)?(?:ghost\s*-?\s*hands?)\b[\s,:.\-!]*",
    re.IGNORECASE,
)
_MODESTY_WAKE_RE = re.compile(
    r"^\s*(?:(?:hey|ok|okay|yo)[\s,]+)?(?:modesty)\b[\s,:.\-!]*",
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


def _write_hologram_voice_feed(mode: str, status: str = "", reply: str = "", celebrate: bool = False) -> None:
    try:
        tmp = HOLOGRAM_VOICE_FEED_PATH + ".tmp"
        payload = json.dumps(
            {"mode": mode, "status": status[:48], "reply": reply[-420:], "celebrate": bool(celebrate)},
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


def _pop_complete_sentences(buf: str) -> tuple[list[str], str]:
    """Extract ready-to-speak sentences from streaming buffer while keeping partial tail."""
    out: list[str] = []
    cur = buf
    while True:
        m = re.search(r"([.!?]+(?:\s+|$)|\n+)", cur)
        if not m:
            break
        piece = cur[: m.end()].strip()
        rest = cur[m.end() :]
        if len(piece) >= 24 or ("\n" in m.group(0) and len(piece) >= 12):
            cleaned = _clean_for_tts(piece, max_chars=260)
            if cleaned:
                out.append(cleaned)
            cur = rest
        else:
            break
    return out, cur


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
    """20ms frame speech VAD with adaptive noise floor + background noise/clack rejection."""

    def __init__(self, short_silence_ms: int = 340, long_silence_ms: int = 520) -> None:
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
        # Stricter threshold (3.4x room noise, min 0.022) & tighter human speech ZCR [0.018..0.34]
        thresh = max(0.022, self.noise_rms * 3.4)
        voiced = (rms >= thresh) and (0.018 <= zc <= 0.34)

        if not self.speaking:
            if not voiced:
                self.noise_rms = self.noise_rms * 0.94 + min(rms, 0.04) * 0.06
                self.consecutive_voiced = 0
                return "none"
            self.consecutive_voiced += 1
            if self.consecutive_voiced >= 6:  # 120ms sustained human speech rejects knocks/coughs/fans!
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
            had_speech = self.speech_ms >= 280
            self.reset()
            return "ready" if had_speech else "none"
        return "none"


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

    def _dispatch_command(self, cmd: str) -> str:
        low = cmd.lower().strip(" .!?")
        # 0) Emergency stop / barge-in cancellation across both Reflex loop & Ghosthand daemon
        if low in ("stop", "cancel", "abort", "halt", "stop that", "cancel that", "never mind"):
            if self.reflex_url:
                _http_post_json(f"{self.reflex_url}/cancel", {}, timeout=0.6)
            _http_post_json(f"{self.ghosthand_url}/cancel", {}, timeout=0.6)
            return "ghosthand:cancel"
        # 1) Instant Sight & Hand-Tracking toggles (persisted on disk by ghosthand_sight.py)
        if low in ("hands off", "hand tracking off", "turn off hand tracking", "turn off the hand tracking", "disable hand tracking", "pause hands", "pause hand tracking"):
            _http_post_json(f"{self.sight_url}/mode", {"hand_control": False}, timeout=1.0)
            return "sight:hand_control=off"
        if low in ("hands on", "hand tracking on", "turn on hand tracking", "turn on the hand tracking", "enable hand tracking", "resume hands", "resume hand tracking"):
            _http_post_json(f"{self.sight_url}/mode", {"hand_control": True}, timeout=1.0)
            return "sight:hand_control=on"
        if low in ("clutch mode", "hand clutch", "enable clutch mode"):
            _http_post_json(f"{self.sight_url}/mode", {"engage_mode": "clutch"}, timeout=1.0)
            return "sight:engage_mode=clutch"
        if low in ("intent mode", "normal hand mode", "default hand mode"):
            _http_post_json(f"{self.sight_url}/mode", {"engage_mode": "intent"}, timeout=1.0)
            return "sight:engage_mode=intent"
        if low in ("hud on", "show hud", "show reticle", "reticle on"):
            _http_post_json(f"{self.sight_url}/overlay/hud", {"enabled": True}, timeout=1.0)
            return "sight:hud=on"
        if low in ("hud off", "hide hud", "hide reticle", "reticle off"):
            _http_post_json(f"{self.sight_url}/overlay/hud", {"enabled": False}, timeout=1.0)
            return "sight:hud=off"
        if low in ("gaze jump off", "disable gaze jump"):
            _http_post_json(f"{self.sight_url}/mode", {"gaze_jump": False}, timeout=1.0)
            return "sight:gaze_jump=off"
        if low in ("gaze jump on", "enable gaze jump"):
            _http_post_json(f"{self.sight_url}/mode", {"gaze_jump": True}, timeout=1.0)
            return "sight:gaze_jump=on"
        # 2) Direct sub-millisecond Wayland /uinput commands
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

        # Optional workspace prefix ("on desktop ..." / "on ghost ...")
        target_ws = "ghost"
        goal_cmd = cmd
        m_ws = re.match(r"^(?:on|in)\s+(?:the\s+)?(desktop|ghost)\b[\s,:]+(.+)$", cmd, re.IGNORECASE)
        if m_ws:
            target_ws = m_ws.group(1).lower()
            goal_cmd = m_ws.group(2).strip()

        # 3) Fast Tier-0 / Tier-1 path (<25ms deictic / direct / AT-SPI / logprobs) BEFORE waking the 35B reflex loop!
        fast_ws = "desktop" if m_ws is None else target_ws
        fast_res = _http_post_json(
            f"{self.ghosthand_url}/act_intent",
            {"goal": goal_cmd, "workspace": fast_ws, "verify": False, "allow_vision_fallback": False},
            timeout=1.8,
        )
        if isinstance(fast_res, dict):
            if fast_res.get("needs_confirmation") and "risky" in str(fast_res.get("reason") or "").lower():
                return f"ghosthand:confirm_required ({fast_res.get('reason') or 'risky'})"
            if fast_res.get("executed"):
                src = (fast_res.get("decision") or {}).get("source") or "fast"
                return f"ghosthand:tier01[{src}] ok=True"

        # 4) Escalate multi-step / visual goals to the streaming reflex loop, falling back to full /act_intent.
        if self.reflex_url:
            queued = _http_post_json(
                f"{self.reflex_url}/goal",
                {"text": goal_cmd, "workspace": target_ws},
                timeout=3.0,
            )
            if queued is not None:
                return f"reflex:goal[{target_ws}] queued={bool(queued.get('ok'))}"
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
            sd.play(pcm, samplerate=sr, blocking=True)
        except Exception as err:
            self.tts_error = str(err)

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
            ctx_bits.append("User made eye contact with your 3D holographic mouse to speak directly to you. Keep your spoken response concise and natural.")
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
                    played_any = True
                    self._play_wav_bytes(wav_b)
            finally:
                if played_any:
                    time.sleep(0.16)
                self._tts_speaking = False

        t_synth = threading.Thread(target=_synth_worker, daemon=True)
        t_play = threading.Thread(target=_play_worker, daemon=True)
        t_synth.start()
        t_play.start()

        reply_chunks: list[str] = []
        tts_buf = ""
        tts_chars_queued = 0
        MAX_TTS_CHARS = 580
        err_msg: str | None = None
        try:
            req = urllib.request.Request(f"{self.modesty_url}/api/chat", data=body, headers=headers, method="POST")
            with urllib.request.urlopen(req, timeout=90.0) as resp:
                hdr_sid = resp.headers.get("X-Session-Id") or resp.headers.get("x-session-id")
                if not self._modesty_session_id and hdr_sid:
                    self._modesty_session_id = str(hdr_sid).strip()
                for raw_line in resp:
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
                                sents, tts_buf = _pop_complete_sentences(tts_buf)
                                for s in sents:
                                    if tts_chars_queued < MAX_TTS_CHARS:
                                        synth_q.put(s)
                                        tts_chars_queued += len(s)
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
            _write_hologram_voice_feed("idle", "READY", reply, True)
            return f"modesty:replied+qwen_tts ({len(reply)} chars, tts={self.last_tts_ms:.0f}ms)"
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

            # 1) Explicit "Ghosthand ..." command anywhere on screen
            cmd = strip_wake_word(text)
            if cmd is not None:
                if cmd:
                    _http_post_json(f"{self.sight_url}/voice_state", {"state": "wake", "latch": False}, timeout=0.2)
                    act = self._dispatch_command(cmd)
                    self.last_action = f"wake:{act} ({stt_ms:.0f}ms)"
                return

            # 2) Looking at the 3D Holographic Mouse (zero wake word!) OR explicit "Modesty ..."
            modesty_prompt = strip_modesty_wake_word(text)
            if addressed_hologram or modesty_prompt is not None:
                prompt = modesty_prompt if modesty_prompt else text
                if addressed_hologram and modesty_prompt is None and is_background_noise_transcript(prompt):
                    self.last_action = f"ignored:noise_filler ({prompt})"
                    return
                if prompt:
                    _http_post_json(f"{self.sight_url}/voice_state", {"state": "wake", "latch": False}, timeout=0.2)
                    act = self._talk_to_modesty(prompt, work_target, via_hologram=addressed_hologram)
                    tag = "hologram_gaze" if addressed_hologram else "modesty_wake"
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
            if self.paused or self._tts_speaking:
                return
            try:
                self._audio_q.put_nowait(bytes(indata))
            except queue.Full:
                pass

        def _latch_speech_start() -> None:
            res = _http_post_json(f"{self.sight_url}/voice_state", {"state": "listening", "latch": True}, timeout=0.25)
            with self._speech_latch_lock:
                self._speech_latch = res if isinstance(res, dict) else {}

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
                    "wake_word_only": daemon.wake_word_only,
                    "tts_url": daemon.tts_url,
                    "tts_voice": daemon.tts_voice,
                    "last_tts_ms": daemon.last_tts_ms,
                    "tts_error": daemon.tts_error,
                    "session_id": daemon._modesty_session_id,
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
