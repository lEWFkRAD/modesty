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
import difflib
import http.client
import http.server
import io
import json
import os
import queue
import re
import signal
import socketserver
import subprocess
import sys
import threading
import time
import urllib.parse
import urllib.request
import wave
from pathlib import Path
from typing import Any, Iterable, Iterator

import numpy as np

_SCRIPTS_DIR = Path(__file__).resolve().parent
if str(_SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(_SCRIPTS_DIR))

import ghosthand_apps as programs  # noqa: E402
import ghosthand_routines as routines  # noqa: E402
from ghosthand_common import (  # noqa: E402
    HOLOGRAM_VOICE_FEED_PATH,
    HTTP_POOL as _HTTP_POOL,
    ghosthand_auth_header as _ghosthand_auth_header,
    http_get_json as _http_get_json,
    http_post_json as _http_post_json,
    write_hologram_feed,
)
from ghosthand_decider import is_compound_goal  # noqa: E402

try:
    import sounddevice as sd  # type: ignore
except Exception:
    sd = None

SAMPLE_RATE = 16000
BLOCK_SAMPLES = 320  # 20 ms frames
DEFAULT_PORT = 8768
DEFAULT_STT_URL = os.environ.get("MODESTY_STT_URL", "http://127.0.0.1:8120/stt/pcm")
DEFAULT_TTS_URL = os.environ.get("MODESTY_TTS_URL", "http://127.0.0.1:8122/tts")
DEFAULT_TTS_STREAM_URL = os.environ.get("MODESTY_TTS_STREAM_URL", "")
DEFAULT_TTS_FALLBACK_URL = os.environ.get("MODESTY_TTS_FALLBACK_URL", "http://127.0.0.1:8120/tts")
DEFAULT_TTS_VOICE = os.environ.get("MODESTY_TTS_VOICE", "joi")
DEFAULT_SIGHT_URL = os.environ.get("MODESTY_SIGHT_URL", "http://127.0.0.1:8769").rstrip("/")
DEFAULT_GHOSTHAND_URL = os.environ.get("MODESTY_GHOSTHAND_URL", "http://127.0.0.1:8767").rstrip("/")
VOICE_SESSION_FILE = Path.home() / ".modesty" / "hologram_voice_session.txt"

_WAKE_RE = re.compile(
    r"^\s*(?:(?:hey|ok|okay|yo)[\s,]+)?(?:ghost\s*-?\s*hands?|ghost\s+and|go\s+stand|coast\s+hands?)\b[\s,:.\-!]*",
    re.IGNORECASE,
)
_MODESTY_WAKE_RE = re.compile(
    r"^\s*(?:(?:hey|ok|okay|yo)[\s,]+)?(?:(?:modesty|modesti|modisty|montesty)\b|modest(?=\s*[,.!]|\s*$))[\s,:.\-!]*",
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
    write_hologram_feed(mode, status=status, reply=reply, celebrate=celebrate, energy=energy)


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


# The STT server primes Whisper with a list that starts "Ghosthand, Modesty, Barbatos, Alacritty, ...".
# On a very short clip Whisper can carry on reciting it, which must never become a command.
_STT_HINT_RE = re.compile(
    r"^\s*(ghosthand|modesty)(?:[\s,.]+(?:ghosthand|modesty|barbatos|alacritty|firefox|git|cargo|pytest)\b)+[\s,.]*$"
    r"|^\s*(ghosthand)[\s,.]+modesty[\s,.]+barbatos\b.*$",
    re.IGNORECASE,
)


def drop_stt_hint_echo(text: str) -> str:
    """"Ghosthand, Modesty, Barbatos," -> "Ghosthand,": keep the word that was said, not the recited list."""
    m = _STT_HINT_RE.match(text)
    return f"{m.group(1) or m.group(2)}," if m else text


def _stt_pcm(pcm16_bytes: bytes, stt_url: str, language: str = "en") -> tuple[str, float]:
    t0 = time.perf_counter()
    try:
        url = f"{stt_url}?sample_rate={SAMPLE_RATE}&language={language}"
        data = _HTTP_POOL.post(url, pcm16_bytes, "application/octet-stream", timeout=4.0)
        if data is None:
            return "", (time.perf_counter() - t0) * 1000.0
        d = json.loads(data.decode("utf-8"))
        return drop_stt_hint_echo(str(d.get("text") or "").strip()), (time.perf_counter() - t0) * 1000.0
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

    def finish(self, min_speech_ms: int = 220) -> bool:
        """End the utterance now. Returns False if it was too short to be speech."""
        had_speech = self.speech_ms >= min_speech_ms
        self.reset()
        return had_speech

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
            return "ready" if self.finish() else "none"
        return "none"


# How long a pause ends an utterance. The transcript decides which one applies.
PAUSE_INSTANT_MS = 260  # a whole known command: "scroll down"
PAUSE_COMPLETE_MS = 380  # reads as finished
PAUSE_UNFINISHED_MS = 900  # stops on a word that needs another: "open the ..."
PAUSE_WAKE_MS = 1500  # only the wake word so far: "Ghosthand, ..."
WAKE_ARMED_S = 6.0
CONTINUE_GAP_MS = 1500  # "... and then hit refresh", said this soon after a command, still belongs to it

_INSTANT_COMMANDS = frozenset({
    "stop", "cancel", "stop that", "cancel that", "never mind", "scroll down", "scroll up", "page down", "page up",
    "copy", "copy that", "paste", "paste that", "paste here", "undo", "undo that", "redo", "select all", "save that",
    "click that", "click here", "click this", "tap that", "double click that", "double click here", "right click that",
    "right click here", "press enter", "hit enter", "press escape", "escape", "close tab", "new tab",
})
_UNFINISHED_LAST_WORDS = frozenset(
    "a an the my your to of in on at for from with into onto about and or but then so if when because "
    "is are was were do does can could would should will not i you we they it's what's where how why which who "
    "click press tap hit open close type write dictate select choose find search focus switch launch show go "
    "double right scroll please hey ok okay as remember".split()
)


def pause_needed_ms(text: str) -> int:
    """How much silence should end an utterance that so far reads as `text`."""
    if not text.strip():
        return PAUSE_COMPLETE_MS
    rest = strip_wake_word(text)
    if rest is None:
        rest = strip_modesty_wake_word(text)
    said = re.sub(r"[^a-z0-9' ]+", " ", (text if rest is None else rest).lower()).split()
    if not said:
        return PAUSE_WAKE_MS
    if " ".join(said) in _INSTANT_COMMANDS:
        return PAUSE_INSTANT_MS
    if said[-1] in _UNFINISHED_LAST_WORDS:
        return PAUSE_UNFINISHED_MS
    return PAUSE_COMPLETE_MS


FOLLOWUP_S = 30.0  # after a command, how long the next one needs no wake word
BROWSER_START_S = 6.0
_BROWSER_TITLES = {"chrome": "Google Chrome", "firefox": "Firefox", "chromium": "Chromium", "brave": "Brave", "edge": "Edge"}
NAME_CONVO_S = 10.0  # after "Modesty ...", and after each reply: time to go on without repeating the name
CALL_CONVO_S = 60.0  # the same for a voice call opened from the 3D mouse
HANDS_FREE_S = 600.0  # the same after "keep listening"
_LEAD_IN_RE = re.compile(r"^(?:(?:and|then|now|next|okay|ok|please|also)[\s,]+)+", re.IGNORECASE)
_FOLLOWUP_VERBS = frozenset(
    "click press tap hit open close type write dictate select choose scroll copy paste undo redo save switch focus "
    "find search launch highlight double right page go show point remember forget run".split()
)
# Everyday talk that starts like a command.
_NOT_A_COMMAND_RE = re.compile(
    r"^(?:open\s+(?:to|for|up\s+(?:to|about))|close\s+(?:to|enough|call)|hit\s+(?:me|him|her|them|us)|"
    r"find\s+(?:out|it|that|him|her)|run\s+(?:that|it|this|out|into|by|to|late)|right(?!\s+click)|double(?!\s+click)|"
    r"page(?!\s+(?:up|down))|go(?!\s+(?:back|forward|to|up|down)\b)|go\s+(?:to\s+(?:sleep|bed|work|lunch|dinner|hell|the\s+(?:store|bathroom|gym))|up\s+to|down\s+to)|"
    r"show\s+(?:me(?!\s+where)|him|her|them|up|off)|point\s+(?:is|being|taken)|remember\s+(?:when|that|how|what|to|the\s+time)|"
    r"forget\s+(?:it|about|that|him|her)|save\s+(?:it\s+for|your|me|some|room)|press\s+(?:on|release)|write\s+(?:me|him|her|them|back)|"
    r"type\s+of|tap\s+out|search\s+me|choose\s+(?:your|wisely))\b",
    re.IGNORECASE,
)
_KEEP_LISTENING_RE = re.compile(
    r"^(?:keep\s+listening|stay\s+(?:on|with\s+me|awake)|start\s+listening|go\s+hands[\s-]*free|hands[\s-]*free(?:\s+(?:on|mode))?)$",
    re.IGNORECASE,
)

_DONE_LISTENING_RE = re.compile(
    r"^(?:(?:ok|okay|alright|thanks|thank\s+you)[\s,]+)*(?:i'?m\s+done|we'?re\s+done|all\s+done|that'?s\s+(?:all|it)|that\s+is\s+all|"
    r"stop\s+listening|go\s+to\s+sleep|goodbye|bye)(?:[\s,]+(?:for\s+now|thanks|thank\s+you))*$",
    re.IGNORECASE,
)


def followup_command(text: str) -> str | None:
    """`text` without its lead-in if it is clearly meant as a command, else None. Used when no wake word was said."""
    said = _LEAD_IN_RE.sub("", (text or "").strip()).strip()
    low = re.sub(r"[^a-z0-9' -]+", " ", said.lower()).strip()
    words = low.split()
    if not words or (text or "").rstrip().endswith("?") and not _LOOK_AND_ASK_RE.match(low):
        return None
    if low in _INSTANT_COMMANDS or _KEEP_LISTENING_RE.match(low) or _DONE_LISTENING_RE.match(low) or _LOOK_AND_ASK_RE.match(low):
        return said
    if len(words) < 2 or words[0] not in _FOLLOWUP_VERBS or _NOT_A_COMMAND_RE.match(low):
        return None
    return said


_WEBSITES = {
    "google": "https://www.google.com", "gmail": "https://mail.google.com",
    "google calendar": "https://calendar.google.com", "google drive": "https://drive.google.com",
    "google docs": "https://docs.google.com", "google sheets": "https://sheets.google.com",
    "google maps": "https://www.google.com/maps", "youtube": "https://www.youtube.com",
    "amazon": "https://www.amazon.com", "ebay": "https://www.ebay.com", "wikipedia": "https://www.wikipedia.org",
    "github": "https://github.com", "reddit": "https://www.reddit.com", "facebook": "https://www.facebook.com",
    "linkedin": "https://www.linkedin.com", "netflix": "https://www.netflix.com", "chatgpt": "https://chatgpt.com",
    "irs": "https://www.irs.gov", "quickbooks online": "https://qbo.intuit.com",
}
_OPEN_SITE_RE = re.compile(
    r"^(?:please\s+)?(?:open(?:\s+up)?|go\s+to|pull\s+up|bring\s+up|take\s+me\s+to|launch)\s+(?:the\s+)?(.+?)"
    r"(?:\s+(?:website|web\s*site|site|home\s*page))?(?:\s+(?:in|on)\s+(?:my|the|a)\s+(?:new\s+)?(?:browser|tab))?$"
)
_DOMAIN_RE = re.compile(r"^(?:[a-z0-9][a-z0-9-]*\.)+(?:com|org|net|gov|edu|io|ai|dev|app|co|us|tv|info)$")


def website_url(cmd: str) -> str | None:
    """The address if `cmd` only asks to open a website: a well-known name, or a spoken one like "irs dot gov"."""
    m = _OPEN_SITE_RE.match(re.sub(r"\s+", " ", cmd.lower()).strip(" .!?,"))
    if not m:
        return None
    name = m.group(1).strip()
    if name in _WEBSITES:
        return _WEBSITES[name]
    domain = re.sub(r"\s+dot\s+", ".", name)
    return f"https://{domain}" if _DOMAIN_RE.match(domain) else None


def continued_command(first: str, whole: str) -> str | None:
    """What `whole` adds to the command `first`: "open settings" + "open settings and then hit refresh" -> "hit refresh"."""
    said = strip_wake_word(whole)
    if said is None:
        said = whole  # the wake word came on its own, before `first`
    done = re.findall(r"[a-z0-9']+", first.lower())
    if not done:
        return None
    words = list(re.finditer(r"[a-z0-9']+", said.lower()))
    n = len(done)
    # Two passes over the same audio can differ by a letter ("setting", "settings").
    if len(words) < n or any(
        difflib.SequenceMatcher(None, w.group(), d).ratio() < 0.8 for w, d in zip(words, done)
    ):
        return None
    links = 0
    while n + links < len(words) and words[n + links].group() in ("and", "then"):
        links += 1
    if not links or n + links >= len(words):
        return None
    return said[words[n + links].start() :].strip()


ROUTINE_BREAK_S = 180.0  # commands further apart than this are not one routine
_POINTER_COMMANDS = frozenset({
    "click", "click that", "click here", "click this", "tap that", "double click", "double click that",
    "double click here", "right click", "right click that", "right click here",
})


def _is_blind_step(say: str) -> bool:
    """True for keys, typing and scrolling, which land wherever the focus is."""
    low = say.lower().strip(" .!?")
    return bool(re.match(r"^(?:type|dictate|write|scroll|press\s+(?:enter|escape)|hit\s+enter)\b", low)) or low in _INSTANT_COMMANDS


class DesktopInput:
    """Mouse and keyboard for the real desktop.

    Ghosthand Sight owns the virtual devices while it runs. It also owns the camera, so it is
    often off, and voice clicks must still work then: fall back to devices of our own.
    """

    def __init__(self, sight_url: str) -> None:
        self.sight_url = sight_url
        self._mouse: Any = None
        self._keyboard: Any = None
        self._lock = threading.Lock()
        self._armed = False  # only a started daemon may touch the real keyboard and mouse

    def _local(self) -> tuple[Any, Any]:
        with self._lock:
            if self._mouse is None:
                from sight.uinput_io import UinputKeyboard, UinputRelativeMouse

                self._mouse, self._keyboard = UinputRelativeMouse(), UinputKeyboard()
            return self._mouse, self._keyboard

    def prepare(self) -> None:
        """Create the devices early: the compositor ignores input from a device it just met."""
        self._armed = True
        if not self._sight_up():
            mouse, keyboard = self._local()
            mouse._ensure_open()
            keyboard._ensure_open()

    def _sight_up(self) -> bool:
        return _http_get_json(f"{self.sight_url}/health", timeout=0.2) is not None

    def send(self, kind: str, body: dict[str, Any], timeout: float = 2.0) -> bool:
        if self._sight_up():
            res = _http_post_json(f"{self.sight_url}/uinput/{kind}", body, timeout=timeout)
            return res is not None and res.get("ok", True) is not False
        if not self._armed:
            return False
        try:
            mouse, keyboard = self._local()
        except Exception:
            return False
        if kind == "click":
            return bool(mouse.click(str(body.get("button") or "left"), int(body.get("count") or 1)))
        if kind == "scroll":
            return bool(mouse.scroll_hires(int(body.get("ticks") or 0) * 120))
        if kind == "key":
            return bool(keyboard.press_key(str(body.get("key") or ""), ctrl=bool(body.get("ctrl"))))
        if kind == "dictate":
            return int(keyboard.type_text(str(body.get("text") or ""))) > 0
        return False

    def close(self) -> None:
        self._armed = False
        with self._lock:
            for dev in (self._mouse, self._keyboard):
                if dev is not None:
                    dev.close()
            self._mouse = self._keyboard = None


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


class _EarlyTranscript:
    """Transcribes during the end-of-speech pause, so the text is ready when the pause is long enough."""

    def __init__(self, pcm: bytes, stt_url: str) -> None:
        self._out: tuple[str, float] = ("", 0.0)
        self._pause_ms: int | None = None
        self._thread = threading.Thread(target=self._run, args=(pcm, stt_url), daemon=True)
        self._thread.start()

    def _run(self, pcm: bytes, stt_url: str) -> None:
        self._out = _stt_pcm(pcm, stt_url)
        self._pause_ms = pause_needed_ms(self._out[0])

    @property
    def pause_ms(self) -> int:
        """Silence to wait for. Until the text is known, assume a normal sentence end."""
        return self._pause_ms if self._pause_ms is not None else PAUSE_COMPLETE_MS

    @property
    def has_words(self) -> bool:
        return bool(self._out[0]) and not is_background_noise_transcript(self._out[0])

    def result(self) -> tuple[str, float]:
        self._thread.join(timeout=4.5)
        return self._out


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
        self.desktop_input = DesktopInput(sight_url)
        self.tts_stream_url = DEFAULT_TTS_STREAM_URL or f"{tts_url.rstrip('/')}/stream"
        self._tts_stream_ok = True
        self.last_first_audio_ms: float = 0.0
        self.last_turn: dict[str, float] = {}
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
        self._heard_lock = threading.Lock()
        self._heard_ring: list[dict[str, Any]] = []
        self._heard_seq: int = 0
        self.last_tts_ms: float = 0.0
        self.tts_error: str | None = None
        self._tts_speaking = False
        self._tts_speak_lock = threading.Lock()
        self._tts_abort = threading.Event()
        self._turn_lock = threading.Lock()
        self._turn_seq: int = 0
        self._convo_active: bool = False
        self._convo_quiet_s: float = NAME_CONVO_S
        self._convo_until: float = 0.0
        self._hangups: int = 0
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
        self.routines = routines.RoutineStore()
        self._done_lock = threading.Lock()
        self._done: list[dict[str, Any]] = []  # recent spoken commands, for "remember this as ..."
        self._routine_stop: threading.Event | None = None  # set while a routine runs
        self._last_command = ""  # what the previous utterance asked for, if it was a command
        self._followup_until: float = 0.0  # until then, commands need no wake word
        self._hands_free = False
        self._wake_until: float = 0.0  # a bare "Ghosthand" makes the next utterance a command
        self._stop = threading.Event()
        self._audio_q: queue.Queue[bytes] = queue.Queue(maxsize=250)
        self._thread: threading.Thread | None = None

    def _uinput(self, kind: str, body: dict[str, Any], label: str, timeout: float = 2.0) -> str:
        """Send desktop input and say so out loud if it did not happen."""
        state = _http_get_json(f"{self.ghosthand_url}/desktop/blocked", timeout=0.8)
        if isinstance(state, dict) and state.get("blocked"):
            # Dictated words must never end up in a password box.
            self.speak_text("A system prompt is open, so I didn't do that.")
            return f"uinput:FAILED {label} (system prompt open)"
        if self.desktop_input.send(kind, body, timeout=timeout):
            return f"uinput:{label}"
        self._play_earcon("cancel")
        return f"uinput:FAILED {label}"

    def start(self) -> None:
        threading.Thread(target=self.desktop_input.prepare, daemon=True).start()
        self._thread = threading.Thread(target=self._run, daemon=True)
        self._thread.start()

    def stop(self) -> None:
        self._stop.set()
        if self._thread is not None:
            self._thread.join(timeout=2.0)
        self.desktop_input.close()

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
        self._hangups += 1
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
        self._stop_routine()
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
                    self._tts_abort.clear()
                    if self._countdown_cancel.is_set():
                        return
                    try:
                        self._play_pcm(self._synth_stream(warn))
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

    # ---- Named routines -------------------------------------------------

    def _stop_routine(self) -> None:
        stop = self._routine_stop
        if stop is not None:
            stop.set()

    def _reflex_status(self) -> dict[str, Any]:
        st = _http_get_json(f"{self.reflex_url}/status", timeout=0.5) if self.reflex_url else None
        return st if isinstance(st, dict) else {}

    def _goal_mark(self) -> Any:
        return (self._reflex_status().get("last_goal_metrics") or {}).get("started_ms")

    def _await_goal(self, mark: Any, stop: threading.Event | None = None, timeout: float = 60.0) -> dict[str, Any] | None:
        """Wait for the goal queued after `mark` was read. None if it was stopped or never finished."""
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline and not self._stop.is_set() and not (stop is not None and stop.is_set()):
            st = self._reflex_status()
            m = st.get("last_goal_metrics") or {}
            if st and not st.get("active_goal") and m.get("started_ms") != mark:
                return m
            time.sleep(0.03)
        return None

    def _note_done(self, cmd: str, result: str, mark: Any, at: float) -> None:
        """Remember a command that acted on the screen, so it can become part of a routine."""
        entry: dict[str, Any] = {"say": cmd.strip(), "at": at, "ok": None, "ready": threading.Event()}
        low = cmd.lower().strip(" .!?")
        if "deictic" in result or low in _POINTER_COMMANDS:
            entry["why_not"] = "it depends on where the mouse is"
        elif "countdown" in result:
            entry["why_not"] = "it's a risky action"
        elif result.startswith(("reflex:goal", "reflex:steered")):
            def _watch() -> None:
                m = self._await_goal(mark)
                entry["ok"] = bool(m and m.get("done") and not m.get("cancelled"))
                if m and m.get("not_found"):
                    self.speak_text("I don't see that on the screen.")
                entry["ready"].set()

            threading.Thread(target=_watch, daemon=True, name="goal-watch").start()
        elif result.startswith("uinput:") or "tier01" in result:
            entry["ok"] = "FAILED" not in result
        else:
            return  # a question or a setting, not a step
        if entry["ok"] is not None or "why_not" in entry:
            entry["ready"].set()
        with self._done_lock:
            self._done = (self._done + [entry])[-40:]

    def _save_routine(self, name: str, count: int | None) -> str:
        problem = routines.name_problem(name)
        if problem:
            self.speak_text(problem)
            return f"routine:bad_name ({name})"
        with self._done_lock:
            items = list(self._done)
        if count is not None:
            items = items[-count:]
        else:
            # "This" is the run of commands leading up to now: stop at a long break or the last save.
            later, picked = time.monotonic(), []
            for e in reversed(items):
                if later - e["at"] > ROUTINE_BREAK_S or e.get("saved"):
                    break
                picked.append(e)
                later = e["at"]
            items = picked[::-1]
        for e in items:
            e["ready"].wait(timeout=8.0)
        good = [e for e in items if e["ok"] and "why_not" not in e]
        left_out = [e for e in items if "why_not" in e]
        if not good:
            self.speak_text("There's nothing to save yet. Do the steps first, then tell me the name.")
            return "routine:nothing_to_save"
        if len(good) > routines.MAX_STEPS:
            self.speak_text(f"That's {len(good)} steps, and I can keep {routines.MAX_STEPS}. Say, remember the last five as {name}.")
            return "routine:too_long"
        steps = [
            {"say": e["say"], "gap_s": round(min(e["at"] - p["at"], 30.0), 1) if p else 0.0}
            for p, e in zip([None, *good], good)
        ]
        try:
            replaced = self.routines.put(name, steps)
        except OSError as err:
            self.speak_text("I couldn't save that routine.")
            return f"routine:save FAILED ({err})"
        for e in items:
            e["saved"] = True
        said = ", then ".join(x["say"].strip(" .!?") for x in steps)
        note = f" I left out {left_out[0]['say'].strip(' .!?')}, because {left_out[0]['why_not']}." if left_out else ""
        self.speak_text(f"{'Updated' if replaced else 'Saved'} {name}: {said}.{note}")
        return f"routine:saved ({name}, {len(steps)} steps)"

    def _run_routine(self, routine: dict[str, Any]) -> str:
        stop = threading.Event()
        self._routine_stop = stop
        name, steps = routine["name"], routine["steps"]

        def _worker() -> None:
            failed: tuple[int, str] | None = None
            try:
                before = ""
                for i, step in enumerate(steps):
                    if i:
                        stop.wait(self._routine_pause(before, step))
                    if stop.is_set():
                        break
                    before = self._routine_step(step["say"], stop)
                    if not before:
                        if not stop.is_set():
                            failed = (i, step["say"])
                        break
            finally:
                if self._routine_stop is stop:
                    self._routine_stop = None
            if failed:
                self.last_action = f"routine:stopped ({name}, step {failed[0] + 1})"
                self._play_earcon("cancel")
                self.speak_text(f"{name} stopped at step {failed[0] + 1}, {failed[1].strip(' .!?')}.")
            elif stop.is_set():
                self.last_action = f"routine:cancelled ({name})"
            else:
                self.last_action = f"routine:done ({name}, {len(steps)} steps)"
                self._play_earcon("confirm")

        threading.Thread(target=_worker, daemon=True, name="routine").start()
        return f"routine:started ({name})"

    @staticmethod
    def _routine_pause(previous: str, step: dict[str, Any]) -> float:
        """Time for the screen to catch up. Keys and typing go to whatever has focus, so after a step that
        may open something they wait about as long as the user did (less the time it took to speak)."""
        blind = _is_blind_step(step["say"])
        opened = not previous.startswith("uinput:") or previous.startswith("uinput:enter")
        if blind and opened:
            return max(0.5, min(float(step.get("gap_s") or 0.0) - 1.5, 5.0))
        return 0.4

    def _routine_step(self, say: str, stop: threading.Event) -> str:
        """Do one step and wait for it. Returns what happened, or "" if it did not work."""
        for attempt in range(3):
            if attempt and stop.wait(1.0):
                return ""
            mark = self._goal_mark()
            res = self._do_command(say)
            if "countdown" in res:
                self._countdown_cancel.set()  # risky steps need their own spoken request
                return ""
            if res.startswith("uinput:"):
                return "" if "FAILED" in res else res
            if "tier01" in res:
                return res
            if not res.startswith("reflex:goal") or "queued=True" not in res:
                return ""
            m = self._await_goal(mark, stop)
            if m is None:
                _http_post_json(f"{self.reflex_url}/cancel", {}, timeout=0.5)  # it may have been queued after "stop"
            if m is None or m.get("cancelled"):
                return ""
            if m.get("done") and m.get("actions"):
                return res
            if m.get("actions"):
                return ""  # it did something: trying again could do it twice
        return ""

    def _routine_command(self, cmd: str) -> str | None:
        """Handle a command about routines. None if it is about something else."""
        save = routines.parse_save(cmd)
        if save is not None:
            return self._save_routine(*save)
        if routines.is_list_request(cmd):
            names = self.routines.names()
            self.speak_text(f"You have {', '.join(names)}." if names else "You have no routines yet.")
            return f"routine:list ({len(names)})"
        gone = self.routines.find_to_forget(cmd)
        if gone is not None:
            try:
                self.routines.delete(gone)
            except OSError as err:
                self.speak_text("I couldn't change your routines.")
                return f"routine:forget FAILED ({err})"
            self.speak_text(f"Forgot {gone}.")
            return f"routine:forgot ({gone})"
        found = self.routines.find(cmd)
        return self._run_routine(found) if found is not None else None

    def followup_open(self) -> bool:
        return time.monotonic() < self._followup_until

    def _open_followup(self) -> None:
        self._followup_until = time.monotonic() + (HANDS_FREE_S if self._hands_free else FOLLOWUP_S)
        if not self._convo_active:
            _write_hologram_voice_feed("listening", "LISTENING", "", False)

    def _close_followup(self) -> None:
        self._followup_until, self._hands_free = 0.0, False
        if not self._convo_active:
            _write_hologram_voice_feed("idle", "READY", "", False)

    def _open_convo(self, quiet_s: float) -> None:
        """Always with a limit: left open, everything said in the room afterwards goes to Modesty."""
        self._convo_active = True
        self._convo_quiet_s = quiet_s
        self._convo_until = time.monotonic() + quiet_s

    def _convo_tick(self) -> None:
        if not self._convo_active or self._tts_speaking:
            return
        if time.monotonic() >= self._convo_until:
            self._convo_active = False  # not hangup(): a reply still being worked out should be heard
            _write_hologram_voice_feed("idle", "READY", "", False)

    def _followup_tick(self) -> None:
        self._convo_tick()
        if self._followup_until and not self.followup_open():
            was_hands_free = self._hands_free
            self._close_followup()
            if was_hands_free:
                self._play_earcon("cancel")

    def _listening_command(self, cmd: str) -> str | None:
        """"Keep listening" and "that's all". None if `cmd` is something else."""
        low = cmd.lower().strip(" .!?,")
        if _KEEP_LISTENING_RE.match(low):
            self._hands_free = True
            self._open_followup()
            self.speak_text("Okay, I'm listening.")
            return "listening:hands_free"
        if _DONE_LISTENING_RE.match(low) and not self._convo_active:
            self._close_followup()
            self._play_earcon("cancel")
            return "listening:off"
        return None

    def _without_wake_word(self, text: str, looking_at_mouse: bool) -> str | None:
        """The command in `text` if it may be acted on although nobody said "Ghosthand"."""
        if not (self.followup_open() or looking_at_mouse) or strip_modesty_wake_word(text) is not None:
            return None
        cmd = followup_command(text)
        if cmd is None and self.followup_open() and self.routines.has(text):
            cmd = text.strip()
        return cmd

    def _dispatch_command(self, cmd: str, work_target: dict[str, Any] | None = None) -> str:
        handled = self._listening_command(cmd)
        if handled is not None:
            return handled
        self._open_followup()
        try:
            return self._dispatch_action(cmd, work_target=work_target)
        finally:
            if self._followup_until:
                self._open_followup()  # count from when the command is done

    def _dispatch_action(self, cmd: str, work_target: dict[str, Any] | None = None) -> str:
        # Anything new the user says takes over from a routine that is still running.
        if self._routine_stop is not None:
            self._stop_routine()
            if self.reflex_url:
                _http_post_json(f"{self.reflex_url}/cancel", {}, timeout=0.5)
        handled = self._routine_command(cmd)
        if handled is not None:
            return handled
        at, mark = time.monotonic(), self._goal_mark()
        res = self._do_command(cmd, work_target=work_target)
        self._note_done(cmd, res, mark, at)
        return res

    def _open_program(self, app: programs.App) -> str:
        from ghosthand_desktop import GnomeWindows

        self._play_earcon("wake")
        res = programs.open_app(app, GnomeWindows(dict(os.environ)))
        if res.startswith("failed"):
            self.speak_text(f"I couldn't open {app.name}.")
        else:
            self._play_earcon("confirm")
        return f"program:{app.name} ({res})"

    def _open_website(self, url: str) -> str:
        """Open `url` in the default browser and bring that window to the front."""
        try:
            # Its own scope: a browser started from here must outlive this service and its memory limit.
            proc = subprocess.Popen(
                ["systemd-run", "--user", "--scope", "--collect", "--quiet", "--slice=app.slice", "xdg-open", url],
                stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True,
            )
            browser = subprocess.run(
                ["xdg-settings", "get", "default-web-browser"], capture_output=True, text=True, timeout=3.0
            ).stdout.lower()
        except (OSError, subprocess.SubprocessError) as err:
            self.speak_text("I couldn't open the browser.")
            return f"website:FAILED {url} ({err})"
        title = next((t for k, t in _BROWSER_TITLES.items() if k in browser), "")
        deadline = time.monotonic() + BROWSER_START_S
        while time.monotonic() < deadline:
            if proc.poll():
                self.speak_text("I couldn't open the browser.")
                return f"website:FAILED {url} (exit {proc.returncode})"
            focused = title and _http_post_json(
                f"{self.ghosthand_url}/do",
                {"action": "focus", "window_title": title, "workspace": "desktop", "verify": False},
                timeout=1.5,
            )
            if focused and focused.get("ok"):
                self._play_earcon("confirm")
                return f"website:{url}"
            if not title and proc.poll() == 0:
                break
            time.sleep(0.25)
        return f"website:{url} (window not brought to the front)"

    def _do_command(self, cmd: str, work_target: dict[str, Any] | None = None) -> str:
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
                {"x": rx, "y": ry, "radius": 320, "workspace": "desktop"},
                timeout=1.5,
            ) or {}
            ctx_parts: list[str] = []
            win = reg.get("window")
            if isinstance(win, dict) and win.get("title"):
                ctx_parts.append(f"window={win['title']!r}")
            ocr_txt = str(reg.get("ocr_text") or "").strip()
            if not ocr_txt and isinstance(reg.get("nearby_text"), list):
                ocr_txt = " | ".join(str(t) for t in reg["nearby_text"][:8] if t)
            if ocr_txt:
                ctx_parts.append(f"text={ocr_txt[:360]!r}")
            raw_ctrls = reg.get("controls") or reg.get("nearby_controls") or []
            ctrls = [str(c.get("label") or c.get("role") or "") for c in raw_ctrls[:8] if isinstance(c, dict) and (c.get("label") or c.get("role"))]
            if ctrls:
                ctx_parts.append(f"controls={', '.join(ctrls)}")
            ctx_note = f" [Look-and-Ask region: {'; '.join(ctx_parts)}]" if ctx_parts else ""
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
            res = self._uinput("key", {"key": _CTRL_SHORTCUTS[low], "ctrl": True}, f"ctrl+{_CTRL_SHORTCUTS[low]}")
            if "FAILED" not in res:
                self._play_earcon("confirm")
            return res
        if low in ("click", "click that", "click here", "click this", "tap that"):
            return self._uinput("click", {"button": "left", "count": 1}, f"click ({cmd})")
        if low in ("double click", "double click that", "double click here"):
            return self._uinput("click", {"button": "left", "count": 2}, f"double_click ({cmd})")
        if low in ("right click", "right click that", "right click here"):
            return self._uinput("click", {"button": "right", "count": 1}, f"right_click ({cmd})")
        if low.startswith("scroll down"):
            ticks = -10 if ("lot" in low or "page" in low) else -5
            return self._uinput("scroll", {"ticks": ticks}, f"scroll_down ({cmd})")
        if low.startswith("scroll up"):
            ticks = 10 if ("lot" in low or "page" in low) else 5
            return self._uinput("scroll", {"ticks": ticks}, f"scroll_up ({cmd})")
        if low in ("press enter", "hit enter", "enter"):
            return self._uinput("key", {"key": "enter"}, "enter")
        if low in ("escape", "press escape"):
            return self._uinput("key", {"key": "escape"}, "escape")
        if low in ("recenter", "recenter eyes", "recenter gaze"):
            _http_post_json(f"{self.sight_url}/calibrate/recenter", {"nx": 0.5, "ny": 0.5})
            return "sight:recenter"
        # Explicit wake-word dictation: "Ghosthand type <text>" or "Ghosthand dictate <text>"
        # ("type hello, then click Save" has a second step, so it goes to the reflex loop.)
        m_type = re.match(r"^(?:type|dictate|write)\s+(.+)$", cmd, re.IGNORECASE)
        if m_type and not is_compound_goal(cmd):
            to_type = m_type.group(1).strip()
            return self._uinput(
                "dictate",
                {"text": to_type, "click_to_focus": False, "auto_enter": False},
                f"type ({to_type})",
                timeout=max(1.5, 0.5 + 0.01 * len(to_type)),
            )

        # "Open ...": a program by its full name, then a website, then a program by its short name.
        name = programs.spoken_name(cmd)
        apps = programs.installed() if name else []
        app = programs.find(name, apps, full_name_only=True) if name else None
        url = website_url(cmd) if app is None else None
        if url:
            return self._open_website(url)
        if app is None and name:
            app = programs.find(name, apps)
        on_screen_first = bool(app and name in programs.COMMON_WORDS)
        if app and not on_screen_first:
            return self._open_program(app)

        # Optional workspace / background mode prefix ("in the background ..." / "on desktop ..." / "on ghost ...")
        # Spoken commands are about the screen in front of the user unless they say otherwise.
        target_ws = "desktop"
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
        fast_ws = target_ws
        fast_res = _http_post_json(
            f"{self.ghosthand_url}/act_intent",
            {"goal": goal_cmd, "workspace": fast_ws, "verify": False, "allow_vision_fallback": False, "deadline_ms": 1400},
            timeout=1.8,
        )
        if isinstance(fast_res, dict):
            if fast_res.get("needs_confirmation") and "risky" in str(fast_res.get("reason") or "").lower():
                return self._start_risky_countdown(goal_cmd, fast_ws, str(fast_res.get("reason") or "risky"), seconds=5)
            if fast_res.get("executed"):
                src = (fast_res.get("decision") or {}).get("source") or "fast"
                return f"ghosthand:tier01[{src}] ok=True"

        if app:
            return self._open_program(app)

        # 4) Escalate multi-step / visual goals to the streaming reflex loop, falling back to full /act_intent.
        if self.reflex_url:
            goal_body: dict[str, Any] = {
                "text": goal_cmd,
                "workspace": target_ws,
                # The fast path has already answered "not me"; asking it again only adds delay.
                "skip_fast": isinstance(fast_res, dict),
            }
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

    def speak_text(self, text: str, voice: str | None = None) -> dict[str, Any]:
        """Speak an arbitrary short remark through the speakers (for the embodied 3D mouse!) with echo suppression + live jaw RMS."""
        cleaned = _clean_for_tts(str(text or ""), max_chars=260)
        if not cleaned:
            return {"ok": False, "error": "empty text"}
        with self._tts_speak_lock:
            if self._tts_speaking:
                return {"ok": False, "busy": True, "error": "already speaking"}
            self._tts_speaking = True

        override_voice = str(voice).strip() if voice else None

        def _worker() -> None:
            try:
                self._tts_abort.clear()
                _write_hologram_voice_feed("speaking", "MOUSE SPEAKING", cleaned, False, energy=0.55)
                self._play_pcm(self._synth_stream(cleaned, voice=override_voice))
            finally:
                self._tts_speaking = False
                _write_hologram_voice_feed("idle", "READY", "", False, energy=0.0)

        threading.Thread(target=_worker, daemon=True).start()
        return {"ok": True, "queued": True, "text": cleaned}

    def get_ears_snapshot(self) -> dict[str, Any]:
        with self._heard_lock:
            items = list(self._heard_ring)
            seq = self._heard_seq
        return {
            "ok": True,
            "seq": seq,
            "mic_open": self.mic_open,
            "paused": self.paused,
            "tts_speaking": self._tts_speaking,
            "convo_active": self._convo_active,
            "no_wake_word_s": round(max(0.0, self._followup_until - time.monotonic()), 1),
            "hands_free": self._hands_free,
            "utterances": self.utterances,
            "last_transcript": self.last_transcript,
            "heard": items,
        }

    def _synth_qwen_wav(self, spoken: str, voice: str | None = None) -> bytes | None:
        t0 = time.perf_counter()
        active_voice = voice or self.tts_voice
        payload = json.dumps({"input": spoken, "text": spoken, "voice": active_voice, "speed": 1.0}).encode("utf-8")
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

    def _synth_stream(self, spoken: str, voice: str | None = None) -> Iterator[tuple[int, bytes]]:
        """Yield (sample_rate, mono PCM16) as it is generated, or in one piece if the server cannot stream."""
        if self._tts_stream_ok:
            url = urllib.parse.urlsplit(self.tts_stream_url)
            conn = http.client.HTTPConnection(url.hostname or "127.0.0.1", url.port or 80, timeout=25.0)
            started = False
            t0 = time.perf_counter()
            try:
                body = json.dumps({"input": spoken, "voice": voice or self.tts_voice, "speed": 1.0})
                conn.request("POST", url.path, body, {"Content-Type": "application/json"})
                resp = conn.getresponse()
                if resp.status == 200:
                    sr = int(resp.headers.get("X-Sample-Rate") or 24000)
                    odd = b""
                    while not self._tts_abort.is_set():
                        data = resp.read1(65536)
                        if not data:
                            break
                        data = odd + data
                        cut = len(data) & ~1
                        odd = data[cut:]
                        if not started:
                            started = True
                            self.last_tts_ms = round((time.perf_counter() - t0) * 1000.0, 1)
                            self.tts_error = None
                        if cut:
                            yield sr, data[:cut]
                    return
                if resp.status in (404, 405):
                    self._tts_stream_ok = False  # older speech server: whole clips only
            except (OSError, http.client.HTTPException) as err:
                self.tts_error = str(err)
                if started:
                    return  # half the sentence is out; starting it over would be worse
            finally:
                conn.close()
        if self._tts_abort.is_set():
            return
        wav_b = self._synth_qwen_wav(spoken, voice=voice)
        if wav_b:
            with wave.open(io.BytesIO(wav_b), "rb") as wf:
                pcm = np.frombuffer(wf.readframes(wf.getnframes()), dtype=np.int16)
                if wf.getnchannels() > 1:
                    pcm = pcm.reshape(-1, wf.getnchannels()).mean(axis=1).astype(np.int16)
                yield wf.getframerate(), pcm.tobytes()

    def _play_pcm(self, pieces: Iterable[tuple[int, bytes]]) -> bool:
        """Play PCM16 pieces on one output stream, so sentences run on without a gap."""
        if sd is None:
            return False
        stream: Any = None
        stream_sr = 0
        last_feed_ts = 0.0
        try:
            for sr, data in pieces:
                if self._tts_abort.is_set() or self._stop.is_set():
                    break
                if stream is None or sr != stream_sr:
                    if stream is not None:
                        stream.stop()
                        stream.close()
                    stream = sd.OutputStream(samplerate=sr, channels=1, dtype="int16", latency="low")
                    stream.start()
                    stream_sr = sr
                    self._tts_speaking = True
                pcm = np.frombuffer(data, dtype=np.int16)
                step = max(1, int(sr * 0.04))  # 40 ms: how fast "stop" cuts the voice off
                for i in range(0, len(pcm), step):
                    if self._tts_abort.is_set() or self._stop.is_set():
                        break
                    sl = pcm[i : i + step]
                    self._tts_out_rms = float(np.sqrt(np.mean((sl.astype(np.float32) / 32768.0) ** 2)))
                    now_f = time.monotonic()
                    if (now_f - last_feed_ts) >= 0.08:
                        last_feed_ts = now_f
                        _write_hologram_voice_feed("speaking", "SPEAKING...", "", False, energy=min(1.25, self._tts_out_rms * 5.2))
                    stream.write(np.ascontiguousarray(sl).reshape(-1, 1))
        except Exception as err:
            self.tts_error = str(err)
        finally:
            self._tts_out_rms = 0.0
            if stream is not None:
                try:
                    if self._tts_abort.is_set():
                        stream.abort()
                    else:
                        stream.stop()
                    stream.close()
                except Exception:
                    pass
        return stream is not None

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
            self._tts_abort.clear()
            try:
                self._play_pcm(self._synth_stream(msg))
            finally:
                self._tts_speaking = False
            _write_hologram_voice_feed("idle", "READY", msg, False)
            return f"modesty:new_session ({new_sid})"
        ctx_bits: list[str] = []
        if via_hologram:
            ctx_bits.append(
                "User made eye contact with your 3D holographic mouse to speak directly to you. "
                "Keep your spoken response concise and natural. "
                "If they ask what they are looking at or ask about their screen, call cua_sight_region(workspace='desktop') "
                "(or cua_observe(workspace='desktop')) to see a sharp foveated crop centered on their live gaze point. "
                "If they ask to open or interact with apps on their desktop, default to workspace='desktop' unless they ask for the ghost workspace."
            )
        if isinstance(work_target, dict):
            nx = work_target.get("nx")
            ny = work_target.get("ny")
            px = work_target.get("x")
            py = work_target.get("y")
            sn = work_target.get("snapped") if isinstance(work_target.get("snapped"), dict) else None
            coord_s = f"pixel ({px}, {py}) / norm ({nx}, {ny})" if (px is not None and py is not None) else f"normalized ({nx}, {ny})"
            if sn and (sn.get("label") or sn.get("role")):
                lbl = sn.get("label") or sn.get("role")
                ctx_bits.append(f"Immediately prior pointer/gaze target: '{lbl}' ({sn.get('role') or 'control'}) at {coord_s}.")
            elif nx is not None and ny is not None:
                ctx_bits.append(f"Immediately prior pointer/gaze location: {coord_s}.")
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
        play_q: queue.Queue[tuple[int, bytes] | None] = queue.Queue()
        t_turn = time.perf_counter()
        turn_ms: dict[str, float] = {}

        def _synth_worker() -> None:
            try:
                while True:
                    sent = synth_q.get()
                    if sent is None:
                        return
                    if self._tts_abort.is_set():
                        continue
                    for piece in self._synth_stream(sent):
                        play_q.put(piece)
            finally:
                play_q.put(None)

        def _pieces() -> Iterator[tuple[int, bytes]]:
            while True:
                piece = play_q.get()
                if piece is None:
                    return
                if "first_audio_ms" not in turn_ms:
                    turn_ms["first_audio_ms"] = round((time.perf_counter() - t_turn) * 1000.0, 1)
                    self.last_first_audio_ms = turn_ms["first_audio_ms"]
                yield piece

        def _play_worker() -> None:
            try:
                played = self._play_pcm(_pieces())
                if played and not self._tts_abort.is_set():
                    time.sleep(0.16)
            finally:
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
                            turn_ms.setdefault("first_text_ms", round((time.perf_counter() - t_turn) * 1000.0, 1))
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
        self.last_turn = dict(turn_ms)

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

    def _on_partial(self, pcm_bytes: bytes) -> None:
        """Check the first words. If they are the wake word, get the screen ready before the user finishes."""
        text, _ = _stt_pcm(pcm_bytes, self.stt_url)
        first = _LEAD_IN_RE.sub("", text.strip().lower()).split()[:1]
        if strip_wake_word(text) is None and not (self.followup_open() and first and first[0] in _FOLLOWUP_VERBS):
            return
        _http_post_json(f"{self.sight_url}/voice_state", {"state": "wake", "latch": False}, timeout=0.2)
        if self.reflex_url:
            _http_post_json(f"{self.reflex_url}/prewarm", {"workspace": "desktop"}, timeout=0.5)

    def _handle_utterance(
        self,
        pcm_bytes: bytes,
        latch: dict[str, Any] | None = None,
        early: _EarlyTranscript | None = None,
        joined: bytes | None = None,
    ) -> None:
        """`joined` is this utterance with the one just before it, when they were only a beat apart."""
        try:
            text, stt_ms = early.result() if early is not None else ("", 0.0)
            if not text:
                text, stt_ms = _stt_pcm(pcm_bytes, self.stt_url)
            if not text:
                return
            self.utterances += 1
            self.last_transcript = text
            latch = latch or {}
            addressed_hologram = bool(latch.get("addressed_modesty"))
            if not is_background_noise_transcript(text):
                with self._heard_lock:
                    self._heard_seq += 1
                    self._heard_ring.append({
                        "seq": self._heard_seq,
                        "ts": round(time.time(), 2),
                        "text": text,
                        "addressed_hologram": addressed_hologram,
                    })
                    if len(self._heard_ring) > 12:
                        self._heard_ring = self._heard_ring[-12:]
            work_target = latch.get("last_work_target")
            in_convo = self._convo_active

            # 0) Wake-word-free emergency cancel while a risky countdown pill is ticking!
            if (self._countdown_active or self._routine_stop is not None) and text.lower().strip(" .!?") in ("stop", "cancel", "abort", "no", "wait", "stop that", "cancel that"):
                self.cancel_action()
                self.last_action = f"countdown:voice_aborted ({text})"
                return

            # 1) Explicit "Ghosthand ..." command anywhere on screen (preserves active Modesty call!)
            cmd = strip_wake_word(text)
            armed, self._wake_until = time.monotonic() < self._wake_until, 0.0
            if cmd is None and armed and strip_modesty_wake_word(text) is None and not is_background_noise_transcript(text):
                cmd = text.strip()
            previous, self._last_command = self._last_command, ""
            if cmd is None and not in_convo and joined and previous:
                # A clipped fragment is not safe to act on ("then hit" was once heard as "don't hit"),
                # so read both halves together.
                cmd = continued_command(previous, _stt_pcm(joined, self.stt_url)[0])
            if cmd is None and (not in_convo or addressed_hologram):
                cmd = self._without_wake_word(text, addressed_hologram)
            if cmd is not None:
                if cmd:
                    self._last_command = cmd
                    _http_post_json(f"{self.sight_url}/voice_state", {"state": "wake", "latch": False}, timeout=0.2)
                    act = self._dispatch_command(cmd, work_target=work_target)
                    self.last_action = f"wake:{act} ({stt_ms:.0f}ms)"
                else:
                    self._wake_until = time.monotonic() + WAKE_ARMED_S
                    self._play_earcon("wake")
                    self.last_action = "wake:armed"
                return

            # 2) Active Modesty conversation (persists until you say "I'm done" / "hang up"),
            #    3D Holographic Mouse eye-contact (zero wake word!), OR explicit "Modesty ..."!
            modesty_prompt = strip_modesty_wake_word(text)
            if in_convo or addressed_hologram or modesty_prompt is not None:
                prompt = modesty_prompt if modesty_prompt is not None else text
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
                if addressed_hologram and not in_convo and modesty_prompt is None and len(prompt.split()) < 3:
                    self.last_action = "ignored:too_short"  # "Great." while glancing at the mouse
                    return
                if not prompt:
                    # Just "Modesty": open the conversation and listen, there is nothing to answer yet.
                    self._open_convo(NAME_CONVO_S)
                    self._play_earcon("wake")
                    _write_hologram_voice_feed("listening", "IN CALL · LISTENING", "", False)
                    self.last_action = "convo:started"
                    return
                if prompt:
                    just_started = not in_convo
                    # A look covers this one sentence. Only the name or a call lets the next one follow without it.
                    keep_open = in_convo or modesty_prompt is not None
                    quiet_s = self._convo_quiet_s if in_convo else NAME_CONVO_S
                    if keep_open:
                        self._open_convo(quiet_s)
                    hangups = self._hangups
                    _http_post_json(f"{self.sight_url}/voice_state", {"state": "wake", "latch": False}, timeout=0.2)
                    if just_started:
                        self._play_earcon("wake")
                    act = self._talk_to_modesty(prompt, work_target, via_hologram=(addressed_hologram or in_convo))
                    if keep_open and self._hangups == hangups:
                        self._open_convo(quiet_s)  # time to answer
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

        # The loop below ends utterances from the transcript; these are only the upper limit.
        vad = AdaptiveSpeechVad(short_silence_ms=PAUSE_WAKE_MS + 200, long_silence_ms=PAUSE_WAKE_MS + 200)
        barge = BargeInDetector()
        was_speaking_tts = False
        pre_ring: list[bytes] = []
        buf = bytearray()
        early: _EarlyTranscript | None = None
        before = bytearray()  # the previous utterance and the pause after it
        gap_ms = CONTINUE_GAP_MS + 1
        lead, pre_len = b"", 0
        partial_marks: list[int] = []  # speech lengths (ms) at which to look for the wake word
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
                    self._followup_tick()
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
                            early = None
                            lead = b""
                            partial_marks = []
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
                        pre_len = len(buf)
                        lead = bytes(before) if gap_ms <= CONTINUE_GAP_MS else b""
                        buf.extend(chunk)
                        early = None
                        partial_marks = [600, 1000]
                        with self._speech_latch_lock:
                            self._speech_latch = {}
                        # Speech-Start Gaze & Hologram Eye-Contact Latch!
                        threading.Thread(target=_latch_speech_start, daemon=True).start()
                    elif vad.speaking or tr == "ready":
                        if len(buf) < SAMPLE_RATE * 2 * 18:
                            buf.extend(chunk)
                        if vad.speaking and vad.silence_ms == 0:
                            early = None  # still talking: an earlier transcript is stale
                            if partial_marks and vad.speech_ms >= partial_marks[0] and not self._convo_active:
                                partial_marks.pop(0)
                                threading.Thread(target=self._on_partial, args=(bytes(buf),), daemon=True).start()
                        elif vad.speaking and vad.silence_ms >= 120:
                            if early is None:
                                early = _EarlyTranscript(bytes(buf), self.stt_url)
                            elif vad.silence_ms >= early.pause_ms:
                                # Short phrases ("hit refresh") have little voiced sound. They count if
                                # they were transcribed as words, or if a yes or no is being waited for.
                                answer_due = self._countdown_active or bool(self._pending_approval_id)
                                counts = answer_due or early.has_words
                                tr = "ready" if vad.finish(80 if counts else 220) else "none"
                        if tr == "ready":
                            utt = bytes(buf)
                            joined = lead + utt[pre_len:] if lead else None
                            before, gap_ms = bytearray(utt), 0
                            buf.clear()
                            with self._speech_latch_lock:
                                latch_snap = dict(self._speech_latch)
                            threading.Thread(target=self._handle_utterance, args=(utt, latch_snap, early, joined), daemon=True).start()
                            early = None
                    else:
                        if gap_ms <= CONTINUE_GAP_MS:
                            before.extend(chunk)
                            gap_ms += 20
                        pre_ring.append(chunk)
                        if len(pre_ring) > 30:  # 600ms: quiet lead-in words ("and then hit") start below the threshold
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
                    "no_wake_word_s": round(max(0.0, daemon._followup_until - time.monotonic()), 1),
                    "hands_free": daemon._hands_free,
                    "wake_word_only": daemon.wake_word_only,
                    "tts_url": daemon.tts_url,
                    "tts_voice": daemon.tts_voice,
                    "last_tts_ms": daemon.last_tts_ms,
                    "tts_streaming": daemon._tts_stream_ok,
                    "last_turn": daemon.last_turn,
                    "tts_error": daemon.tts_error,
                    "session_id": daemon._modesty_session_id,
                    "utterances": daemon.utterances,
                    "barge_in_enabled": daemon.barge_in_enabled,
                    "barge_in_count": daemon.barge_in_count,
                    "routines": daemon.routines.names(),
                    "routines_error": daemon.routines.error,
                    "last_transcript": daemon.last_transcript,
                    "last_action": daemon.last_action,
                })
                return
            if p == "/ears":
                self._json(200, daemon.get_ears_snapshot())
                return
            self._json(404, {"ok": False})

        def do_POST(self) -> None:
            p = self.path.split("?", 1)[0]
            if p == "/speak":
                try:
                    n = int(self.headers.get("Content-Length") or "0")
                    body = json.loads(self.rfile.read(n).decode("utf-8")) if n > 0 else {}
                except Exception:
                    body = {}
                res = daemon.speak_text(body.get("text") or body.get("input") or "", voice=body.get("voice"))
                self._json(200 if res.get("ok") else 409 if res.get("busy") else 400, res)
                return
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
                daemon._open_convo(CALL_CONVO_S)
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
