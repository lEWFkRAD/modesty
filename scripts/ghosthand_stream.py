#!/usr/bin/env python3
"""Ghosthand Streaming Reflex Loop (`ghosthand_stream.py`).

A resident prototype of the Skydive-style computer-use loop, rebuilt on the
public APIs already live on this box:

    * Ghosthand unified daemon  -> http://127.0.0.1:8767  (frames + actions)
    * Barbatos Muse Glimmer 1.5 -> http://127.0.0.1:8010  (OpenAI-compatible, native vision)

The point of this file is the *loop structure*, not a new model. A traditional
computer-use agent is turn-based: screenshot -> model writes a whole reply ->
action runs -> repeat. This prototype keeps a hot model session, feeds only
*changed* frames into it, and executes each short command the instant it is
streamed out. Latency lives in the loop, not the model.

Mapping to the five steps of the teardown:

    1. service that sends screenshots automatically, keeping only changed frames
         -> `Eyes` thread: samples /frame.jpg, perceptual-diff gate.
    2. turn speech into text and send that
         -> goals arrive as text via the control endpoint (voice wiring is a follow-up).
    3. keep sending the newest frame on a loop
         -> `ReflexLoop` re-sends the newest salient frame each react round.
    4. always with the newest frame
         -> only frames that crossed the change threshold are ever sent.
    5. add new frames to a running model, no new request per frame
         -> one hot streaming session per goal; continuation rounds reuse the
            growing conversation so Barbatos' paged-KV prefix cache stays hot.

Usage:
    # run resident, feed goals via curl -X POST :8771/goal -d '{"text":"..."}'
    python ghosthand_stream.py --control-port 8771

    # one-shot a single goal, no control server
    python ghosthand_stream.py --once "open the calculator and add 2+2"

    # benchmark: streaming reflex loop vs a traditional turn-based loop
    python ghosthand_stream.py --bench "click the OK button"
"""

from __future__ import annotations

import argparse
import base64
import io
import json
import os
import queue
import re
import signal
import socket
import sys
import threading
import time
from dataclasses import dataclass, field
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Optional

import numpy as np
import requests
from PIL import Image
from requests.adapters import HTTPAdapter
from urllib3.connection import HTTPConnection

_SCRIPTS_DIR = Path(__file__).resolve().parent
if str(_SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(_SCRIPTS_DIR))

from ghosthand_common import (  # noqa: E402
    HOLOGRAM_VOICE_FEED_PATH as _HOLOGRAM_VOICE_FEED_PATH,
    default_token_path as _default_token_path,
    ghosthand_auth_header as _load_ghosthand_bearer,
    ghosthand_auth_headers,
    load_ghosthand_token as load_ghosthand_auth_token,
    write_hologram_feed,
)


class _NoDelayHTTPAdapter(HTTPAdapter):
    """HTTPAdapter with TCP_NODELAY enabled so localhost POST/GET never hits 40ms Nagle stalls."""

    def init_poolmanager(self, *args, **kwargs):
        opts = list(HTTPConnection.default_socket_options) + [
            (socket.IPPROTO_TCP, socket.TCP_NODELAY, 1),
        ]
        kwargs["socket_options"] = opts
        return super().init_poolmanager(*args, **kwargs)


def _make_nodelay_session(*, with_ghosthand_auth: bool = False) -> requests.Session:
    s = requests.Session()
    adapter = _NoDelayHTTPAdapter(pool_connections=8, pool_maxsize=16)
    s.mount("http://", adapter)
    s.mount("https://", adapter)
    if with_ghosthand_auth:
        auth = _load_ghosthand_bearer()
        if auth:
            s.headers["Authorization"] = auth
    return s

DAEMON_URL_DEFAULT = "http://127.0.0.1:8767"
MODEL_URL_DEFAULT = "http://127.0.0.1:8010"
MODEL_NAME_DEFAULT = "glimmer-1.5-abliterated"

# The daemon display is 1920x1080 and we send frames at that resolution, so the
# model reasons in display space and coordinates map 1:1 to actions.
DISPLAY_W, DISPLAY_H = 1920, 1080
SCALE_X = SCALE_Y = 1.0
_COORD_RE = re.compile(r"-?\d+(?:\.\d+)?")

SYSTEM_PROMPT = f"""\
You are Ghosthand, a real-time computer-use reflex agent. You see the live \
screen and structured UI controls (when available) and you are given the user's goal.

Respond with ONE action per line and nothing else. No markdown, no prose, no \
explanations. Use exactly these commands:

click_id <N>                  (preferred when a matching control [N] is listed in UI controls)
click_target <description>    (semantic target grounded natively by AT-SPI / CUDA NCC / Dexter; e.g. click_target Send button)
double_click_target <desc>
right_click_target <desc>
click <x> <y>                 (pixel coordinates in the attached screenshot or ROI crop)
double_click <x> <y>
right_click <x> <y>
type <text>                   (the rest of the line is typed verbatim)
key <KeyName>                 (e.g. key Return, key Tab, key Escape)
hotkey <k1>+<k2>              (e.g. hotkey ctrl+s)
scroll <ticks>                (negative scrolls down)
wait <ms>                     (pause, e.g. wait 300)
look_full                     (zoom out to the full multi-monitor display if your target isn't in the current foveated view)
done                          (emit this alone when the goal is complete)
not_found                     (emit this alone when what the goal names is not on the screen. Never click something else instead)

Write each action on its own line. Each line executes the instant you stream it. \
Action chunking: when multiple consecutive steps are already visible on screen \
(for example clicking a text field, typing into it, and pressing Return), emit the \
entire cohesive burst on consecutive lines in ONE turn instead of stopping after \
one click (e.g. `click_id 4`, `type hello`, `key Return`, `done`). Prefer `click_id <N>` \
for listed controls and `click_target <desc>` for visible buttons/icons whose exact \
pixels are clearer semantically. If a system prompt asking for a password or permission covers \
the screen, emit only `not_found`: never type into it or press its buttons. The moment the goal is complete, emit `done` and stop."""


# --------------------------------------------------------------------------- #
#  Small helpers
# --------------------------------------------------------------------------- #
def _now_ms() -> float:
    return time.perf_counter() * 1000.0


def _log(msg: str) -> None:
    print(f"[stream {time.strftime('%H:%M:%S')}] {msg}", flush=True)


def _publish_hologram_reflex(mode: str, status: str, detail: str = "", celebrate: bool = False) -> None:
    """Stream non-intrusive live Ghosthand reflex status to the 3D mouse (skips if Modesty voice call is active)."""
    write_hologram_feed(
        mode,
        status=status,
        reply=detail[:220],
        celebrate=celebrate,
        respect_active_call=True,
        reply_limit=220,
    )


# --------------------------------------------------------------------------- #
#  Eyes: continuous capture with a "keep only changed frames" gate
# --------------------------------------------------------------------------- #
@dataclass
class Eyes:
    """Samples the daemon's live frame and only surfaces *changed* frames.

    Idle-gated when `idle_gate=True`: sleeps with zero HTTP/CPU cost between goals,
    and wakes instantaneously when a goal starts. Supports both `ghost` and `desktop`
    workspaces with dynamic frame dimensions.
    """

    daemon_url: str
    fps: float
    change_threshold: float = 6.0  # mean abs gray delta (0-255) to count as changed
    idle_gate: bool = False
    workspace: str = "ghost"

    _session: requests.Session = field(default_factory=requests.Session, repr=False)
    _last_sent_thumb: Optional[np.ndarray] = field(default=None, repr=False)
    _lock: threading.Lock = field(default_factory=threading.Lock, repr=False)
    _active_event: threading.Event = field(default_factory=threading.Event, repr=False)
    _changed_event: threading.Event = field(default_factory=threading.Event, repr=False)

    # latest salient frame (full-res JPEG bytes) + its timestamp & dimensions, guarded by _lock
    salient_jpeg: Optional[bytes] = field(default=None, repr=False)
    salient_ms: float = field(default=0.0, repr=False)
    frame_w: int = field(default=DISPLAY_W)
    frame_h: int = field(default=DISPLAY_H)
    frames_seen: int = field(default=0, repr=False)
    frames_changed: int = field(default=0, repr=False)

    def __post_init__(self) -> None:
        if not self.idle_gate:
            self._active_event.set()

    def set_active(self, active: bool, workspace: Optional[str] = None) -> None:
        with self._lock:
            if workspace and workspace != self.workspace:
                self.workspace = workspace
                self._last_sent_thumb = None
                self.salient_jpeg = None
                self._changed_event.clear()
        if active:
            self._active_event.set()
        elif self.idle_gate:
            self._active_event.clear()

    @property
    def is_active(self) -> bool:
        return self._active_event.is_set()

    def _thumb(self, jpeg: bytes) -> np.ndarray:
        img = Image.open(io.BytesIO(jpeg)).convert("L")
        img = img.resize((48, 27), Image.BILINEAR)
        return np.asarray(img, dtype=np.float32)

    def grab_once(self, workspace: Optional[str] = None) -> Optional[tuple[bytes, float, int, int]]:
        ws = (workspace or self.workspace or "ghost").lower()
        url = self.daemon_url.rstrip("/") + f"/frame.jpg?workspace={ws}"
        try:
            auth_headers = ghosthand_auth_headers()
            r = self._session.get(url, headers=auth_headers, timeout=4.0)
            if r.status_code == 401:
                auth_headers = ghosthand_auth_headers()
                r = self._session.get(url, headers=auth_headers, timeout=4.0)
            if r.status_code != 200 or not r.content:
                return None
            fw = int(r.headers.get("X-Frame-Width") or self.frame_w or DISPLAY_W)
            fh = int(r.headers.get("X-Frame-Height") or self.frame_h or DISPLAY_H)
            now = _now_ms()
            thumb = self._thumb(r.content)
            with self._lock:
                self.frame_w, self.frame_h = fw, fh
                self._last_sent_thumb = thumb
                self.salient_jpeg = None
                self._changed_event.clear()
            return (r.content, now, fw, fh)
        except Exception as exc:
            _log(f"eyes: direct grab error {exc!r}")
            return None

    def run(self, stop: threading.Event) -> None:
        period = 1.0 / max(self.fps, 0.5)
        auth_headers = ghosthand_auth_headers()
        while not stop.is_set():
            if not self._active_event.is_set():
                self._active_event.wait(timeout=0.2)
                continue
            t0 = _now_ms()
            ws = self.workspace
            url = self.daemon_url.rstrip("/") + f"/frame.jpg?workspace={ws}"
            try:
                r = self._session.get(url, headers=auth_headers, timeout=3.0)
                if r.status_code == 401:
                    auth_headers = ghosthand_auth_headers()
                    r = self._session.get(url, headers=auth_headers, timeout=3.0)
                if r.status_code != 200 or not r.content:
                    stop.wait(period)
                    continue
                jpeg = r.content
                fw = int(r.headers.get("X-Frame-Width") or self.frame_w or DISPLAY_W)
                fh = int(r.headers.get("X-Frame-Height") or self.frame_h or DISPLAY_H)
            except Exception as exc:  # daemon briefly busy; keep sampling
                _log(f"eyes: capture error {exc!r}")
                stop.wait(period)
                continue

            self.frames_seen += 1
            thumb = self._thumb(jpeg)
            changed = False
            with self._lock:
                self.frame_w, self.frame_h = fw, fh
                if self._last_sent_thumb is None:
                    changed = True
                else:
                    absdiff = np.abs(thumb - self._last_sent_thumb)
                    delta = float(np.mean(absdiff))
                    strong_pct = float(np.mean(absdiff > 25.0))
                    changed = delta >= self.change_threshold or strong_pct >= 0.005
                if changed:
                    self.frames_changed += 1
                    self._last_sent_thumb = thumb
                    self.salient_jpeg = jpeg
                    self.salient_ms = _now_ms()
                    self._changed_event.set()

            elapsed = _now_ms() - t0
            stop.wait(max(period - elapsed / 1000.0, 0.0))

    def wait_for_salient(self, timeout_s: float = 0.45, cancel_event: Optional[threading.Event] = None) -> Optional[tuple[bytes, float]]:
        """Wait briefly for a post-action UI update to land so react rounds don't race animations."""
        deadline = time.monotonic() + max(0.0, timeout_s)
        while True:
            frame = self.take_salient()
            if frame is not None:
                return frame
            if cancel_event is not None and cancel_event.is_set():
                return None
            rem = deadline - time.monotonic()
            if rem <= 0.0:
                return None
            self._changed_event.wait(timeout=min(rem, 0.08))

    def take_salient(self) -> Optional[tuple[bytes, float]]:
        """Return the newest salient frame once; caller owns it afterwards."""
        with self._lock:
            if self.salient_jpeg is None:
                self._changed_event.clear()
                return None
            frame = (self.salient_jpeg, self.salient_ms)
            self.salient_jpeg = None
            self._changed_event.clear()
            return frame


# --------------------------------------------------------------------------- #
#  Hands: forward a parsed command line to the daemon's cua_do executor
# --------------------------------------------------------------------------- #
_KNOWN_KEYS = sorted(
    ["BackSpace", "Backspace", "Caps_Lock", "Num_Lock", "Scroll_Lock",
     "Page_Down", "Page_Up", "Prior", "Next", "Return", "Escape", "Delete",
     "Insert", "space", "Space", "Tab", "Home", "End", "Left", "Right",
     "Down", "Up", "ctrl", "control", "Ctrl", "Control", "alt", "Alt",
     "shift", "Shift", "cmd", "super", "Super", "meta", "Meta", "esc",
     "Esc", "enter", "Enter", "escape", "return", "backspace", "delete",
     "insert", "home", "end", "page_up", "page_down", "left", "right",
     "up", "down", "tab"] + [f"F{i}" for i in range(1, 13)] + [f"f{i}" for i in range(1, 13)],
    key=len, reverse=True)
_VERB_START = re.compile(
    r"(double_click_target|right_click_target|click_target|double_click_id|right_click_id|click_id|double_click|right_click|look_full|click|type|key|hotkey|scroll|wait|not_found|done)(?![A-Za-z_])",
    re.IGNORECASE)
_VERB_JAM = re.compile(r"(click|hotkey|scroll|wait|done|key)", re.IGNORECASE)
_NUM = r"-?\d+(?:\.\d+)?"


def _key_token(rest: str):
    """Parse one key name from the front of `rest`.

    Returns (key, remainder) or (None, ""). A jammed token such as
    "Escapeclick" is salvaged by splitting at a known-key prefix
    ("Escape" + "click ..."); a token that still contains a protocol
    verb jammed inside it is rejected outright so it is never executed
    as one giant bogus key name (the 2026-12-17 garble).
    """
    rest = rest.lstrip()
    if not rest:
        return None, ""
    m = re.match(r"\S+", rest)
    tok, after = m.group(0), rest[m.end():]
    if tok in _KNOWN_KEYS:
        return tok, after
    for k in _KNOWN_KEYS:
        if tok.startswith(k) and len(tok) > len(k):
            return k, tok[len(k):] + after
    if _VERB_JAM.search(tok[1:]):
        return None, ""
    if re.fullmatch(r"(F\d{1,2}|[A-Za-z]|[A-Za-z][A-Za-z0-9_]{0,24})", tok):
        return tok, after
    return None, ""


def _parse_one(s: str):
    """Parse one command from the front of `s`; return (payload, remainder)."""
    s = s.lstrip()
    if not s:
        return None, ""
    m = _VERB_START.match(s)
    if not m:
        return {"__skip__": True}, ""
    verb = m.group(1).lower()
    rest = s[m.end():]
    if verb == "done":
        return {"__done__": True}, ""
    if verb == "not_found":
        return {"__not_found__": True}, ""
    if verb == "look_full":
        return {"__look_full__": True}, ""
    if verb == "type":
        return {"action": "type", "text": rest.strip()}, ""
    if verb in ("click_target", "double_click_target", "right_click_target"):
        desc = rest.strip().strip('"').strip("'")
        if not desc:
            return {"__skip__": True}, ""
        base_action = verb[:-7]
        return {"action": base_action, "instruction": f"{base_action} {desc}", "target_text": desc}, ""
    if verb in ("click_id", "double_click_id", "right_click_id"):
        mm = re.match(r"\s*\[?(\d+)\]?", rest)
        if not mm:
            return {"__skip__": True}, ""
        base_action = verb[:-3]
        return {"action": base_action, "control_id": int(mm.group(1))}, rest[mm.end():]
    if verb in ("click", "double_click", "right_click"):
        # Tolerate bracketed coords ("click [960, 540]"): take the first
        # two numbers found in the rest of the segment.
        mm = re.search(rf"({_NUM})\D+?({_NUM})", rest)
        if not mm:
            return {"__skip__": True}, ""
        x, y = float(mm.group(1)), float(mm.group(2))
        return {"action": verb, "x": int(x * SCALE_X), "y": int(y * SCALE_Y)}, rest[mm.end():]
    if verb == "key":
        key, remainder = _key_token(rest)
        if key is None:
            return {"__skip__": True}, ""
        return {"action": "key", "key": key}, remainder
    if verb == "hotkey":
        mm = re.match(r"\S+", rest.lstrip())
        if not mm:
            return {"__skip__": True}, ""
        tok = mm.group(0)
        keys = [k for k in tok.split("+") if k]
        ok = all((k in _KNOWN_KEYS or re.fullmatch(r"[A-Za-z][A-Za-z0-9_]{0,24}", k))
                 and not _VERB_JAM.search(k[1:]) for k in keys)
        if not keys or not ok:
            return {"__skip__": True}, ""
        return {"action": "hotkey", "keys": keys}, rest.lstrip()[mm.end():]
    if verb in ("scroll", "wait"):
        mm = re.match(rf"\s*({_NUM})", rest)
        num = float(mm.group(1)) if mm else 0
        rem = rest[mm.end():] if mm else ""
        if verb == "scroll":
            return {"action": "scroll", "ticks": int(num)}, rem
        return {"action": "sleep", "ms": int(num) if mm else 200}, rem
    return {"__skip__": True}, ""


def parse_commands(line: str) -> list:
    """Turn one protocol line into a list of cua_do payloads.

    The model sometimes drops the newline between commands, jamming two
    commands into one line ("key Escapeclick 720 374key Return"). Parse
    and execute each salvaged command in order; reject any segment that
    cannot be parsed cleanly instead of executing it as garbage.
    """
    line = line.strip()
    if not line or line.startswith("#"):
        return []
    out: list = []
    s = line
    while s.strip():
        payload, s = _parse_one(s)
        if payload is None:
            break
        if payload.get("__skip__"):
            _log(f"rejected garbled action segment in line: {line!r}")
            break
        out.append(payload)
        if payload.get("__done__") or payload.get("__not_found__"):
            break
    return out


def parse_command(line: str) -> Optional[dict]:
    """First payload from `parse_commands` (back-compat for single-action callers)."""
    cmds = parse_commands(line)
    if not cmds:
        return {"__skip__": True} if line.strip() else None
    return cmds[0]


def _payload_str(payload: dict) -> str:
    """Short human-readable form of one payload, for logs/metrics."""
    a = payload.get("action", "")
    if a in ("click", "double_click", "right_click"):
        if "control_id" in payload:
            return f"{a}_id {payload.get('control_id')}"
        if payload.get("target_text") and "x" not in payload:
            return f"{a}_target {payload.get('target_text')}"
        return f"{a} {payload.get('x')} {payload.get('y')}"
    if a == "key":
        return f"key {payload.get('key')}"
    if a == "hotkey":
        return "hotkey " + "+".join(payload.get("keys") or [])
    if a == "type":
        return f"type {payload.get('text')}"
    if a == "scroll":
        return f"scroll {payload.get('ticks')}"
    if a == "sleep":
        return f"wait {payload.get('ms')}"
    return str(payload)


class ToolCallFilter:
    """Translate the model's native GUI tool-call XML into protocol lines.

    On image turns the model often ignores the line protocol and emits
        <tool_call><function=hotkey>
        <parameter=k1>win</parameter><parameter=k2>r</parameter>
        </function></tool_call>
    spread across many lines. Buffer a block until </tool_call>, convert
    it to the equivalent protocol line, and pass everything else through
    untouched. Unconvertible blocks are logged and dropped, never executed.
    """

    def __init__(self, emit):
        self.emit = emit
        self.in_block = False
        self.func = None
        self.params: list = []
        self.cur_param = None

    def _translate(self):
        vals = [v for _k, v in self.params]
        by_name = dict(self.params)
        f = (self.func or "").lower()
        line = None
        if f == "hotkey" and vals:
            line = "hotkey " + "+".join(vals)
        elif f in ("key", "press_key") and vals:
            line = f"key {vals[0]}"
        elif f in ("click_target", "double_click_target", "right_click_target") and vals:
            desc = by_name.get("target") or by_name.get("description") or by_name.get("text") or vals[0]
            line = f"{f} {desc}"
        elif f in ("click_id", "double_click_id", "right_click_id") and vals:
            line = f"{f} {vals[0]}"
        elif f in ("click", "double_click", "right_click"):
            x = by_name.get("x", vals[0] if len(vals) > 0 else None)
            y = by_name.get("y", vals[1] if len(vals) > 1 else None)
            if x is not None and y is not None:
                line = f"{f} {x} {y}"
        elif f == "type" and vals:
            line = f"type {vals[0]}"
        elif f in ("wait", "sleep") and vals:
            line = f"wait {vals[0]}"
        elif f == "scroll" and vals:
            line = f"scroll {vals[0]}"
        elif f == "look_full":
            line = "look_full"
        elif f in ("done", "not_found"):
            line = f
        if line:
            self.emit(line)
        else:
            _log(f"rejected untranslatable tool_call: function={self.func!r} params={self.params!r}")

    def feed(self, line: str) -> None:
        s = line.strip()
        if not self.in_block:
            if "<tool_call>" not in s and "<function=" not in s:
                self.emit(line)
                return
            # One-line complete block: translate inline.
            m = re.search(r"<function=(\w+)>(.*?)</function>", s)
            if m and "</tool_call>" in s:
                self.func = m.group(1)
                self.params = re.findall(r"<parameter=\w+>([^<]*)</parameter>", m.group(2))
                self.params = [(str(i), v) for i, v in enumerate(self.params)]
                self._translate()
                self.func, self.params = None, []
                head = s.split("<tool_call>")[0].strip()
                if head:
                    self.emit(head)
                return
            self.in_block = True
            self.func, self.params, self.cur_param = None, [], None
            mf = re.search(r"<function=(\w+)>", s)
            if mf:
                self.func = mf.group(1)
            head = s.split("<tool_call>")[0].strip()
            if head:
                self.emit(head)
            return
        # Inside a block.
        mf = re.search(r"<function=(\w+)>", s)
        if mf:
            self.func = mf.group(1)
            return
        mp = re.match(r"<parameter=(\w+)>(.*)$", s)
        if mp:
            self.cur_param = mp.group(1)
            rest = mp.group(2).strip()
            if rest and not rest.startswith("<"):
                self.params.append((self.cur_param, rest.replace("</parameter>", "").strip()))
                if "</parameter>" in rest:
                    self.cur_param = None
            return
        if s.startswith("</parameter>"):
            self.cur_param = None
            return
        if s.startswith("</function>"):
            return
        if s.startswith("</tool_call>"):
            self._translate()
            self.in_block = False
            self.func, self.params, self.cur_param = None, [], None
            return
        if self.cur_param and s and not s.startswith("<"):
            self.params.append((self.cur_param, s))
            return
        _log(f"rejected garbled action segment in line: {line!r}")


_EXEC_SESSION = _make_nodelay_session(with_ghosthand_auth=True)


def execute_action(
    daemon_url: str,
    payload: dict,
    *,
    session: Optional[requests.Session] = None,
    workspace: str = "ghost",
    mode: str = "drive",
    verify: bool = False,
) -> dict:
    """Run one action immediately via the daemon's /do (cua_do) endpoint using TCP_NODELAY keep-alive HTTP."""
    url = daemon_url.rstrip("/") + "/do"
    body = dict(payload)
    body.setdefault("workspace", workspace)
    body.setdefault("mode", mode)
    body.setdefault("verify", verify)
    body.setdefault("allow_cold_load", False)
    sess = session or _EXEC_SESSION
    try:
        r = sess.post(url, json=body, headers=ghosthand_auth_headers(), timeout=15.0)
        try:
            d = r.json()
        except ValueError:
            d = {}
        ok = r.status_code == 200 and bool(d.get("ok"))
        return {"status": r.status_code, "ok": ok, "error": None if ok else str(d.get("error") or r.text)[:160], "body": (r.text or "")[:200]}
    except Exception as exc:
        return {"status": -1, "ok": False, "error": repr(exc)[:160]}


def resolve_control_payload(
    payload: dict,
    controls_by_id: dict[int, dict],
    *,
    scale_x: float = 1.0,
    scale_y: float = 1.0,
    offset_x: int = 0,
    offset_y: int = 0,
) -> Optional[dict]:
    """Translate `click_id <N>` into native AT-SPI coords, or map screenshot/delta-ROI `click <x> <y>` to display space."""
    if "control_id" in payload:
        cid = int(payload["control_id"])
        ctrl = controls_by_id.get(cid)
        if not ctrl:
            _log(f"unknown control_id {cid}; skipping")
            return None
        out = {"action": payload["action"], "x": int(ctrl["cx"]), "y": int(ctrl["cy"])}
        lbl = str(ctrl.get("label") or "").strip()
        if lbl:
            out["target_text"] = lbl
            out["instruction"] = f"{payload['action']} {lbl}"
        return out
    if payload.get("action") in ("click", "double_click", "right_click") and "x" in payload and "y" in payload:
        if offset_x != 0 or offset_y != 0 or abs(scale_x - 1.0) > 1e-4 or abs(scale_y - 1.0) > 1e-4:
            scaled = dict(payload)
            scaled["x"] = int(offset_x) + int(round(float(payload["x"]) * scale_x))
            scaled["y"] = int(offset_y) + int(round(float(payload["y"]) * scale_y))
            return scaled
    return payload


def _format_snapshot_context(snap: dict) -> tuple[str, dict[int, dict]]:
    """Format compact AT-SPI controls + live gaze pointer from a collapsed /reflex/snapshot payload."""
    controls_by_id: dict[int, dict] = {}
    lines: list[str] = []
    ptr = snap.get("pointer") or {}
    if isinstance(ptr, dict) and ptr.get("fresh"):
        sn = ptr.get("snapped") if isinstance(ptr.get("snapped"), dict) else None
        if sn and (sn.get("label") or sn.get("role")):
            lines.append(
                f"User gaze/pointer is on {sn.get('role') or 'control'} "
                f"\"{sn.get('label') or ''}\" at ({sn.get('cx')}, {sn.get('cy')})."
            )
        elif ptr.get("x") is not None and ptr.get("y") is not None:
            lines.append(f"User gaze/pointer is near ({ptr.get('x')}, {ptr.get('y')}).")

    ctrls = (snap.get("salient_controls") or [])[:25]
    if ctrls:
        ctrl_lines: list[str] = []
        for idx, c in enumerate(ctrls, 1):
            cx, cy = c.get("cx"), c.get("cy")
            if not isinstance(cx, (int, float)) or not isinstance(cy, (int, float)):
                fr = c.get("frame") if isinstance(c.get("frame"), dict) else None
                if fr and fr.get("w", 0) > 0 and fr.get("h", 0) > 0:
                    cx = fr["x"] + fr["w"] * 0.5
                    cy = fr["y"] + fr["h"] * 0.5
                else:
                    continue
            lbl = str(c.get("label") or c.get("value") or "").strip()[:48]
            role = str(c.get("role") or "control").strip()[:24]
            controls_by_id[idx] = {"cx": int(round(cx)), "cy": int(round(cy)), "label": lbl, "role": role}
            ctrl_lines.append(f"[{idx}] {role} \"{lbl}\" ({int(round(cx))}, {int(round(cy))})")
        if ctrl_lines:
            lines.append("Visible UI controls (use `click_id N` when matching):\n" + "\n".join(ctrl_lines))
    return "\n".join(lines), controls_by_id


def _same_picture(a_b64: Optional[str], b_b64: Optional[str]) -> bool:
    """True when two screenshots differ by no more than a blinking caret or a clock tick."""
    if not a_b64 or not b_b64:
        return False
    if a_b64 == b_b64:
        return True
    imgs = []
    for raw in (a_b64, b_b64):
        img = Image.open(io.BytesIO(base64.b64decode(raw)))
        img.draft("L", (img.width // 2, img.height // 2))
        imgs.append(np.asarray(img.convert("L"), dtype=np.int16))
    if imgs[0].shape != imgs[1].shape:
        return False
    return float(np.mean(np.abs(imgs[0] - imgs[1]) > 24)) < 0.0004


def _first_turn(snap: dict, goal_text: str) -> list:
    """Round-1 messages: everything about the screen first, the goal last.

    Order matters for speed. The model reuses its work up to the first difference, so the
    screenshot must come before the words that change from goal to goal.
    """
    ctrl_text, _ = _format_snapshot_context({**snap, "pointer": None})
    sw, sh = int(snap.get("send_w") or DISPLAY_W), int(snap.get("send_h") or DISPLAY_H)
    screen_text = f"Screenshot: {sw}x{sh}"
    if ctrl_text:
        screen_text += f"\n{ctrl_text}"
    return [
        {"role": "system", "content": SYSTEM_PROMPT},
        {
            "role": "user",
            "content": [
                {"type": "text", "text": screen_text},
                {"type": "image_url", "image_url": {"url": "data:image/jpeg;base64," + snap["image_b64"]}},
                {"type": "text", "text": goal_text},
            ],
        },
    ]


_REPEAT_GOAL_RE = re.compile(
    r"\b(?:again|repeat\w*|until|times|twice|thrice|each|every|all|keep|more|another|next)\b|\b\d+\s*x\b", re.I
)


def _same_action(a: dict, b: dict) -> bool:
    """True when two payloads would do the same thing to the same place."""
    act = a.get("action")
    if act != b.get("action"):
        return False
    if act in ("click", "double_click", "right_click"):
        la, lb = str(a.get("target_text") or "").strip().lower(), str(b.get("target_text") or "").strip().lower()
        if la and lb and (la in lb or lb in la):
            return True
        if "x" in a and "x" in b:
            return abs(int(a["x"]) - int(b["x"])) <= 12 and abs(int(a["y"]) - int(b["y"])) <= 12
        return False
    if act == "type":
        return a.get("text") == b.get("text")
    return False


class _OrderedActionExecutor:
    """Non-blocking ordered action worker with zero-verify burst execution and TCP_NODELAY keep-alive."""

    def __init__(
        self,
        daemon_url: str,
        workspace: str,
        cancel_event: threading.Event,
        *,
        mode: str = "drive",
        steer_event: Optional[threading.Event] = None,
    ) -> None:
        self.daemon_url = daemon_url
        self.workspace = workspace
        self.mode = mode
        self.cancel_event = cancel_event
        self.steer_event = steer_event
        self._session = _make_nodelay_session(with_ghosthand_auth=True)
        self._q: queue.Queue = queue.Queue()
        self.executed_count = 0
        self.last_bot_action_ts: float = 0.0
        self.last_click_xy: Optional[tuple[int, int]] = None
        self.payloads: list[dict] = []
        self.delivered: list[dict] = []
        self.results: list[dict] = []
        self._t = threading.Thread(target=self._worker, daemon=True, name="reflex-exec")
        self._t.start()

    def submit(self, payload: dict, raw_line: str) -> None:
        if not self.cancel_event.is_set() and not (self.steer_event and self.steer_event.is_set()):
            self._q.put((payload, raw_line))

    def flush_pending(self) -> int:
        """Drop queued not-yet-started actions (e.g., on mid-flight voice steering)."""
        dropped = 0
        while not self._q.empty():
            try:
                self._q.get_nowait()
                self._q.task_done()
                dropped += 1
            except queue.Empty:
                break
        return dropped

    def _worker(self) -> None:
        while True:
            item = self._q.get()
            if item is None:
                self._q.task_done()
                return
            payload, raw_line = item
            try:
                if self.cancel_event.is_set() or (self.steer_event and self.steer_event.is_set()):
                    continue
                t_exec = _now_ms()
                self.last_bot_action_ts = time.monotonic()
                res = execute_action(
                    self.daemon_url,
                    payload,
                    session=self._session,
                    workspace=self.workspace,
                    mode=self.mode,
                    verify=False,
                )
                self.last_bot_action_ts = time.monotonic()
                self.executed_count += 1
                self.payloads.append(dict(payload))
                if res.get("ok"):
                    self.delivered.append(dict(payload))
                if payload.get("action") in ("click", "double_click", "right_click") and "x" in payload and "y" in payload:
                    self.last_click_xy = (int(payload["x"]), int(payload["y"]))
                self.results.append({
                    "cmd": _payload_str(payload),
                    "status": res.get("status"),
                    "ok": bool(res.get("ok")),
                    "error": res.get("error"),
                    "exec_ms": round(_now_ms() - t_exec, 2),
                    "at_ms": t_exec,
                })
                _publish_hologram_reflex("working", f"REFLEX: {_payload_str(payload)[:26]}", self.mode.upper())
                _log(f"action [{self.mode}] -> {_payload_str(payload)!r} ({res.get('status')}, {_now_ms() - t_exec:.1f}ms)")
            finally:
                self._q.task_done()

    def drain_and_close(self, timeout_s: float = 15.0) -> None:
        if self.cancel_event.is_set():
            self.flush_pending()
        self._q.put(None)
        self._t.join(timeout=timeout_s)


# --------------------------------------------------------------------------- #
#  Brain: one hot streaming session per goal, zero-bottleneck execution
# --------------------------------------------------------------------------- #
class ReflexLoop:
    def __init__(
        self,
        daemon_url: str,
        model_url: str,
        model_name: str,
        max_react_rounds: int = 6,
        session_id: str = "ghosthand-reflex",
        model_max_side: int = 1280,
        react_max_side: int = 960,
        jpeg_quality: int = 72,
        fast_bypass: bool = True,
    ):
        self.daemon_url = daemon_url.rstrip("/")
        self.model_url = model_url.rstrip("/") + "/v1/chat/completions"
        self.model_name = model_name
        self.max_react_rounds = max_react_rounds
        self.session_id = session_id
        self.model_max_side = max(0, int(model_max_side))
        self.react_max_side = max(0, int(react_max_side))
        self.jpeg_quality = max(40, min(95, int(jpeg_quality)))
        self.fast_bypass = bool(fast_bypass)
        self._session = _make_nodelay_session()
        self._daemon_session = _make_nodelay_session(with_ghosthand_auth=True)
        self._ghosthand_headers = ghosthand_auth_headers()
        self.cancel_event = threading.Event()
        self._steer_event = threading.Event()
        self._steer_queue: queue.Queue[str] = queue.Queue()
        self.active_goal: Optional[str] = None
        self.active_mode: str = "drive"
        self._last_daemon_cancel_seq: int = 0
        self._last_daemon_takeover_seq: int = 0
        self.session_warmed: bool = False
        self.last_warm_ms: float = 0.0
        self.last_goal_metrics: Optional[dict] = None
        self._prewarm_lock = threading.Lock()
        self._prewarmed: Optional[tuple[float, str, dict]] = None
        self.last_prewarm_ms: float = 0.0
        scripts_dir = str(Path(__file__).resolve().parent)
        if scripts_dir not in sys.path:
            sys.path.insert(0, scripts_dir)
        from ghosthand_macros import MacroMemory
        self.macros = MacroMemory()

    def cancel(self) -> None:
        """Immediately abort the active reflex goal and stop pending actions."""
        self.cancel_event.set()
        self._steer_event.clear()

    def steer(self, text: str) -> bool:
        """Inject a mid-flight voice steering correction into the active hot KV session."""
        clean = str(text or "").strip()
        if not clean or self.active_goal is None:
            return False
        self._steer_queue.put(clean)
        self._steer_event.set()
        _log(f"mid-flight steer queued: {clean!r}")
        return True

    def _drain_steers(self) -> list[str]:
        items: list[str] = []
        while not self._steer_queue.empty():
            try:
                items.append(self._steer_queue.get_nowait())
            except queue.Empty:
                break
        self._steer_event.clear()
        return items

    def warm_session(self) -> bool:
        """Pre-warm Barbatos X-Basalt-Session KV prefix for SYSTEM_PROMPT so Goal 1 Round 1 hits 100% cache."""
        t0 = _now_ms()
        body = {
            "model": self.model_name,
            "stream": False,
            "temperature": 0.0,
            "max_tokens": 1,
            "reasoning_effort": "none",
            "messages": [
                {"role": "system", "content": SYSTEM_PROMPT},
                {"role": "user", "content": "ready"},
            ],
        }
        try:
            r = self._session.post(
                self.model_url,
                json=body,
                headers={"X-Basalt-Session": self.session_id},
                timeout=15.0,
            )
            if r.status_code == 200:
                self.session_warmed = True
                self.last_warm_ms = round(_now_ms() - t0, 1)
                _log(f"warmed Barbatos KV session {self.session_id!r} in {self.last_warm_ms:.1f}ms")
                return True
        except Exception as exc:
            _log(f"session warm skipped: {exc!r}")
        return False

    def prewarm_screen(self, workspace: str) -> bool:
        """Load the current screen into the model while the user is still speaking.

        The screenshot is most of the prompt. `_first_turn` puts it before the goal, so a
        goal that arrives later reuses this work and only pays for its own few words.
        """
        ws = (workspace or "ghost").lower()
        if self.active_goal is not None or not self._prewarm_lock.acquire(blocking=False):
            return False
        try:
            t0 = _now_ms()
            snap = self._get_snapshot(ws)
            if snap is None or not snap.get("image_b64"):
                return False
            body = {
                "model": self.model_name,
                "stream": False,
                "temperature": 0.0,
                "max_tokens": 1,
                "reasoning_effort": "none",
                "messages": _first_turn(snap, "Goal: wait"),
            }
            r = self._session.post(self.model_url, json=body, headers={"X-Basalt-Session": self.session_id}, timeout=5.0)
            if r.status_code != 200:
                return False
            self._prewarmed = (time.monotonic(), ws, snap)
            self.last_prewarm_ms = round(_now_ms() - t0, 1)
            return True
        except requests.RequestException as exc:
            _log(f"screen prewarm skipped: {exc!r}")
            return False
        finally:
            self._prewarm_lock.release()

    def _reuse_prewarmed(self, ws: str, fresh: dict) -> dict:
        """Return the prewarmed snapshot if the screen still looks the same, else `fresh`."""
        # A prewarm still in flight finishes sooner than a second copy of the same work.
        if self._prewarm_lock.acquire(timeout=0.4):
            self._prewarm_lock.release()
        held, self._prewarmed = self._prewarmed, None
        if held is None or held[1] != ws or time.monotonic() - held[0] > 15.0:
            return fresh
        old = held[2]
        if any(old.get(k) != fresh.get(k) for k in ("salient_controls", "roi", "send_w", "send_h")):
            return fresh
        if not _same_picture(old.get("image_b64"), fresh.get("image_b64")):
            return fresh
        return {**fresh, "image_b64": old["image_b64"], "from_prefetch": True}

    def _try_tier0_bypass(self, goal: str, ws: str) -> Optional[dict]:
        """Try <5ms daemon Tier-0/1 fast path (deictic / direct / AT-SPI) before waking the 35B VLM."""
        if not self.fast_bypass:
            return None
        try:
            r = self._daemon_session.post(
                self.daemon_url + "/act_intent",
                json={"goal": goal, "workspace": ws, "verify": False, "allow_vision_fallback": False, "deadline_ms": 700},
                headers=self._ghosthand_headers,
                timeout=0.9,
            )
            if r.status_code == 401:
                self._ghosthand_headers = ghosthand_auth_headers()
                r = self._daemon_session.post(
                    self.daemon_url + "/act_intent",
                    json={"goal": goal, "workspace": ws, "verify": False, "allow_vision_fallback": False, "deadline_ms": 700},
                    headers=self._ghosthand_headers,
                    timeout=0.9,
                )
            if r.status_code == 200:
                d = r.json()
                is_risky = bool(d.get("needs_confirmation")) and ("risky" in str(d.get("reason") or "").lower())
                if is_risky or d.get("executed"):
                    return d
        except Exception:
            pass
        return None

    def _get_snapshot(
        self,
        ws: str,
        *,
        wait: bool = False,
        max_wait_ms: float = 220.0,
        use_prefetch: bool = False,
        roi_crop: bool = True,
        foveate: Optional[bool] = None,
        zoom_xy: Optional[tuple[int, int]] = None,
    ) -> Optional[dict]:
        """Single collapsed zero-copy daemon snapshot (~0.1ms on prefetch hit, ~2-4ms fresh)."""
        if wait:
            url = (
                f"{self.daemon_url}/reflex/wait_snapshot"
                f"?workspace={ws}&max_side={self.react_max_side}&quality={self.jpeg_quality}"
                f"&max_wait_ms={int(max_wait_ms)}&poll_ms=5&roi_crop={1 if roi_crop else 0}"
            )
            timeout = max(2.0, (max_wait_ms / 1000.0) + 1.5)
        else:
            url = (
                f"{self.daemon_url}/reflex/snapshot"
                f"?workspace={ws}&max_side={self.model_max_side}&quality={self.jpeg_quality}"
                f"&use_prefetch={1 if use_prefetch else 0}"
            )
            if foveate is not None:
                url += f"&foveate={1 if foveate else 0}"
            if zoom_xy is not None:
                url += f"&zoom_x={int(zoom_xy[0])}&zoom_y={int(zoom_xy[1])}"
            timeout = 2.0
        try:
            r = self._daemon_session.get(url, headers=self._ghosthand_headers, timeout=timeout)
            if r.status_code == 401:
                self._ghosthand_headers = ghosthand_auth_headers()
                r = self._daemon_session.get(url, headers=self._ghosthand_headers, timeout=timeout)
            if r.status_code == 200:
                return r.json()
        except Exception as exc:
            _log(f"snapshot error: {exc!r}")
        return None

    def _stream(self, messages: list, max_tokens: int, on_line, *, early_exit: Optional[dict] = None) -> tuple[str, float, float]:
        """Stream one completion (greedy temp=0.0), invoking `on_line(text)` immediately per line."""
        body = {
            "model": self.model_name,
            "stream": True,
            "stream_options": {"include_usage": True},
            "temperature": 0.0,
            "max_tokens": max_tokens,
            "reasoning_effort": "none",
            "messages": messages,
        }
        headers = {"X-Basalt-Session": self.session_id}
        t_start = _now_ms()
        t_first = None
        content_parts: list[str] = []
        line_buf = ""
        self._last_usage = None
        with self._session.post(self.model_url, json=body, headers=headers, stream=True, timeout=120.0) as resp:
            if resp.status_code != 200:
                _log(f"model HTTP {resp.status_code}: {resp.text[:200]}")
                return "", _now_ms() - t_start, _now_ms() - t_start
            for raw in resp.iter_lines():
                if self.cancel_event.is_set():
                    _log("stream aborted via cancel")
                    break
                if self._steer_event.is_set():
                    _log("stream interrupted for mid-flight voice steering")
                    break
                if not raw:
                    continue
                line = raw.decode("utf-8", "ignore")
                if not line.startswith("data:"):
                    continue
                data = line[5:].strip()
                if data == "[DONE]":
                    break
                try:
                    chunk = json.loads(data)
                except json.JSONDecodeError:
                    continue
                if chunk.get("usage"):
                    self._last_usage = chunk["usage"]
                choices = chunk.get("choices") or []
                if not choices:
                    continue
                delta = choices[0].get("delta") or {}
                piece = delta.get("content")
                if not piece:
                    continue
                if t_first is None:
                    t_first = _now_ms()
                content_parts.append(piece)
                line_buf += piece
                while "\n" in line_buf:
                    complete, line_buf = line_buf.split("\n", 1)
                    if on_line is not None and not self.cancel_event.is_set() and not self._steer_event.is_set():
                        on_line(complete)
                        if early_exit is not None and (early_exit.get("done") or early_exit.get("look_full")):
                            return "".join(content_parts), ((t_first - t_start) if t_first else 0.0), (_now_ms() - t_start)
        t_end = _now_ms()
        if line_buf.strip() and on_line is not None and not self.cancel_event.is_set() and not self._steer_event.is_set():
            on_line(line_buf)
        return "".join(content_parts), ((t_first - t_start) if t_first else 0.0), (t_end - t_start)

    def _start_mouse_takeover_guard(
        self,
        executor: _OrderedActionExecutor,
        stop_evt: threading.Event,
        takeover_flag: dict,
    ) -> Optional[threading.Thread]:
        """Instant physical mouse-nudge takeover during desktop Drive Mode (zero /dev/input permissions needed)."""
        try:
            scripts_dir = str(Path(__file__).resolve().parent)
            if scripts_dir not in sys.path:
                sys.path.insert(0, scripts_dir)
            from sight.uinput_io import DesktopCursorReader
        except Exception:
            return None
        reader = DesktopCursorReader()
        if not reader.available:
            return None
        init = reader.query_px()
        if init is None:
            reader.close()
            return None

        def _watch() -> None:
            last_x, last_y = init[0], init[1]
            try:
                while not stop_evt.is_set() and not self.cancel_event.is_set():
                    stop_evt.wait(0.06)
                    if stop_evt.is_set() or self.cancel_event.is_set():
                        break
                    st = reader.query_px()
                    if st is None:
                        continue
                    cx, cy, _ = st
                    # Ignore cursor moves right after Ghosthand's own XTest click
                    if (time.monotonic() - executor.last_bot_action_ts) < 0.45:
                        last_x, last_y = cx, cy
                        continue
                    dist = ((cx - last_x) ** 2 + (cy - last_y) ** 2) ** 0.5
                    last_x, last_y = cx, cy
                    if dist >= 85.0:
                        takeover_flag["reason"] = "mouse_nudge"
                        self.cancel_event.set()
                        _log(f"human mouse takeover detected (delta={dist:.0f}px) — halting goal")
                        break
            finally:
                reader.close()

        t = threading.Thread(target=_watch, daemon=True, name="mouse-takeover")
        t.start()
        return t

    def run_goal(self, goal: str, eyes: Optional[Eyes] = None, workspace: str = "ghost", mode: Optional[str] = None, skip_fast: bool = False) -> dict:
        """Run one goal through the zero-bottleneck streaming reflex loop."""
        ws = (workspace or "ghost").lower()
        eff_mode = (mode or ("background" if ws == "ghost" else "drive")).strip().lower()
        if eff_mode not in ("drive", "background", "coach"):
            eff_mode = "background" if ws == "ghost" else "drive"
        self.cancel_event.clear()
        self._drain_steers()
        self.active_goal = goal
        self.active_mode = eff_mode
        t_goal_start = _now_ms()
        metrics: dict = {
            "goal": goal,
            "workspace": ws,
            "mode": eff_mode,
            "actions": [],
            "rounds": 0,
            "steers": [],
            "roi_crops": 0,
            "recoveries": 0,
            "foveated": False,
            "macro_replay": False,
            "from_prefetch": False,
            "tier0_bypass": False,
            "cancelled": False,
            "takeover": False,
            "started_ms": t_goal_start,
        }
        _publish_hologram_reflex("working", f"GHOSTHAND: {eff_mode.upper()}", goal[:80])

        # 0) Zero-VLM Tier-0/1 fast bypass (~1-5ms for direct/deictic/AT-SPI goals; skipped in coach mode!)
        fast = None if (eff_mode == "coach" or skip_fast) else self._try_tier0_bypass(goal, ws)
        if fast is not None:
            self.active_goal = None
            wall_ms = round(_now_ms() - t_goal_start, 2)
            metrics["tier0_bypass"] = True
            metrics["wall_ms"] = wall_ms
            if fast.get("needs_confirmation"):
                metrics["needs_confirmation"] = True
                metrics["done"] = False
            else:
                metrics["done"] = True
                metrics["first_action_ms"] = wall_ms
                metrics["actions"] = [{"cmd": str(fast.get("chosen_action") or goal), "status": 200, "exec_ms": wall_ms, "at_ms": _now_ms()}]
                _publish_hologram_reflex("idle", f"DONE ({wall_ms:.0f}ms)", goal[:80], celebrate=True)
            self.last_goal_metrics = metrics
            return metrics

        done_flag = {"done": False, "look_full": False, "missing": False}
        # Actions from earlier rounds that landed and changed the screen. Doing one of them
        # again is a mistake (a second "Send") unless the goal asks for repetition.
        settled: list[dict] = []
        skipped = {"n": 0}
        allow_repeats = bool(_REPEAT_GOAL_RE.search(goal))
        takeover_flag: dict = {}
        state_ref: dict = {"by_id": {}, "scale_x": 1.0, "scale_y": 1.0, "offset_x": 0, "offset_y": 0}
        executor = _OrderedActionExecutor(
            self.daemon_url,
            ws,
            self.cancel_event,
            mode=eff_mode,
            steer_event=self._steer_event,
        )
        guard_stop = threading.Event()
        guard_thread = (
            self._start_mouse_takeover_guard(executor, guard_stop, takeover_flag)
            if (ws == "desktop" and eff_mode == "drive")
            else None
        )
        active_app = "any"
        try:
            # 1) Single collapsed zero-copy snapshot (consumes speech-start speculative prefetch if warm!)
            snap = self._get_snapshot(ws, wait=False, use_prefetch=False)
            if snap is not None:
                snap = self._reuse_prewarmed(ws, snap)
            roi_r1 = None
            roi_kind_r1 = None
            dw, dh = DISPLAY_W, DISPLAY_H
            if snap is not None:
                self._last_daemon_cancel_seq = int(snap.get("cancel_seq") or self._last_daemon_cancel_seq)
                self._last_daemon_takeover_seq = int(snap.get("takeover_seq") or self._last_daemon_takeover_seq)
                metrics["from_prefetch"] = bool(snap.get("from_prefetch"))
                if snap.get("prefetch_age_ms") is not None:
                    metrics["prefetch_age_ms"] = snap.get("prefetch_age_ms")
                aw = snap.get("active_window") if isinstance(snap.get("active_window"), dict) else {}
                active_app = str(aw.get("app_name") or aw.get("title") or "any")
                dw = int(snap.get("display_w") or DISPLAY_W)
                dh = int(snap.get("display_h") or DISPLAY_H)

                # 1b) Self-Healing Procedural Macro Replay (<15ms, 0 VLM tokens!)
                if eff_mode != "coach":
                    cached_steps = self.macros.lookup(ws, active_app, goal)
                    if cached_steps:
                        _publish_hologram_reflex("working", "MACRO REPLAY", goal[:80])
                        all_ok = True
                        replay_actions: list[dict] = []
                        for st_step in cached_steps:
                            if self.cancel_event.is_set():
                                all_ok = False
                                break
                            t_st = _now_ms()
                            r_st = execute_action(
                                self.daemon_url,
                                st_step,
                                session=self._daemon_session,
                                workspace=ws,
                                mode=eff_mode,
                                verify=False,
                            )
                            ok_st = bool(r_st.get("ok"))
                            replay_actions.append({
                                "cmd": _payload_str(st_step),
                                "status": r_st.get("status"),
                                "exec_ms": round(_now_ms() - t_st, 2),
                                "at_ms": t_st,
                            })
                            if not ok_st:
                                all_ok = False
                                break
                        if all_ok and replay_actions:
                            metrics["macro_replay"] = True
                            metrics["actions"] = replay_actions
                            metrics["done"] = True
                            metrics["wall_ms"] = round(_now_ms() - t_goal_start, 2)
                            metrics["first_action_ms"] = round(replay_actions[0]["at_ms"] - t_goal_start, 2)
                            self.last_goal_metrics = metrics
                            _publish_hologram_reflex("idle", f"MACRO ({metrics['wall_ms']:.0f}ms)", goal[:80], celebrate=True)
                            _log(f"macro replay succeeded in {metrics['wall_ms']:.1f}ms ({len(replay_actions)} steps)")
                            return metrics
                        # Self-heal: UI drifted -> invalidate macro and fall through seamlessly to VLM!
                        self.macros.invalidate(ws, active_app, goal)
                        _log(f"macro replay drifted for {goal!r}; invalidated & escalating to VLM")

                ui_ctx, controls_by_id = _format_snapshot_context(snap)
                state_ref["by_id"] = controls_by_id
                state_ref["scale_x"] = float(snap.get("scale_x") or 1.0)
                state_ref["scale_y"] = float(snap.get("scale_y") or 1.0)
                roi_r1 = snap.get("roi")
                roi_kind_r1 = snap.get("roi_kind")
                if isinstance(roi_r1, list) and len(roi_r1) == 4:
                    state_ref["offset_x"] = int(roi_r1[0])
                    state_ref["offset_y"] = int(roi_r1[1])
                    metrics["foveated"] = (roi_kind_r1 == "foveated")
                    state_ref["cropped"] = True
                else:
                    state_ref["offset_x"] = 0
                    state_ref["offset_y"] = 0
                img_b64 = snap.get("image_b64")
                sw = int(snap.get("send_w") or DISPLAY_W)
                sh = int(snap.get("send_h") or DISPLAY_H)
                metrics["snapshot_ms"] = snap.get("capture_ms", 0.0)
            else:
                ui_ctx = ""
                img_b64 = None
                sw, sh = DISPLAY_W, DISPLAY_H
                if eyes is not None:
                    grabbed = eyes.grab_once(workspace=ws)
                    if grabbed is not None:
                        img_b64 = base64.b64encode(grabbed[0]).decode()
                        sw, sh = grabbed[2], grabbed[3]

            def on_line(line: str) -> None:
                if self.cancel_event.is_set() or self._steer_event.is_set():
                    return
                for payload in parse_commands(line):
                    if payload.get("__done__"):
                        done_flag["done"] = True
                        return
                    if payload.get("__look_full__"):
                        done_flag["look_full"] = True
                        return
                    if payload.get("__not_found__"):
                        if state_ref.get("cropped"):
                            done_flag["look_full"] = True  # it may be outside the part we looked at
                        else:
                            done_flag["done"] = done_flag["missing"] = True
                        return
                    if payload.get("__skip__"):
                        continue
                    resolved = resolve_control_payload(
                        payload,
                        state_ref["by_id"],
                        scale_x=state_ref["scale_x"],
                        scale_y=state_ref["scale_y"],
                        offset_x=state_ref["offset_x"],
                        offset_y=state_ref["offset_y"],
                    )
                    if resolved is None:
                        continue
                    if not allow_repeats and any(_same_action(resolved, p) for p in settled):
                        skipped["n"] += 1
                        _log(f"skipped repeat of delivered action {_payload_str(resolved)!r}")
                        continue
                    executor.submit(resolved, line)
                    if eff_mode == "coach" and resolved.get("action") in ("click", "double_click", "right_click"):
                        done_flag["done"] = True
                        return

            goal_text = f"Workspace: {ws} | Mode: {eff_mode}\nGoal: {goal}\n"
            if isinstance(roi_r1, list) and len(roi_r1) == 4:
                goal_text += (
                    f"Foveated high-res view ({sw}x{sh} cropped from offset {roi_r1[0]},{roi_r1[1]} "
                    f"size {roi_r1[2]}x{roi_r1[3]} of full {dw}x{dh} display). Pixel `click <x> <y>` is relative "
                    f"to this view; `click_id N` uses full screen. Emit `look_full` if the target is on another monitor.\n"
                )
            if eff_mode == "coach":
                goal_text += (
                    "COACH MODE (dry-run highlight): Do NOT perform edits. Emit ONE "
                    "`click_id N`, `click_target <desc>`, or `click <x> <y>` for the target to "
                    "highlight on screen for the user, then emit `done`.\n"
                )
            gaze_ctx, _ = _format_snapshot_context({"pointer": (snap or {}).get("pointer")})
            if gaze_ctx:
                goal_text += f"\n{gaze_ctx}\n"
            goal_text += (
                "\nExecute it. One action per line. If these actions finish the goal, end this same "
                "reply with `done`."
            )

            messages: list = [{"role": "system", "content": SYSTEM_PROMPT}]
            if img_b64 and snap is not None:
                messages = _first_turn({**snap, "image_b64": img_b64}, goal_text)
            elif img_b64:
                messages.append({
                    "role": "user",
                    "content": [
                        {"type": "text", "text": goal_text},
                        {"type": "image_url", "image_url": {"url": "data:image/jpeg;base64," + img_b64}},
                    ],
                })
            else:
                messages.append({"role": "user", "content": f"Goal: {goal}\n\nNo screen available. Emit `done`."})

            assistant_buffer: list[str] = []
            _filter = ToolCallFilter(on_line)
            filtered_on_line = _filter.feed

            # Round 1
            metrics["rounds"] += 1
            prev_exec = executor.executed_count
            content, t_first, t_total = self._stream(messages, max_tokens=256, on_line=filtered_on_line, early_exit=done_flag)
            metrics["first_token_ms"] = round(t_first, 1)
            metrics["stream_ms"] = round(t_total, 1)
            assistant_buffer.append(content)
            done = done_flag["done"]
            failed: list[dict] = []

            def _recheck_done(is_done: bool, since: int) -> bool:
                """The model says `done` before its actions have run. Do not believe it if one failed."""
                nonlocal failed
                if not is_done or self.cancel_event.is_set():
                    return is_done
                executor._q.join()
                failed = [r for r in executor.results[since:] if not r["ok"]]
                if failed:
                    done_flag["done"] = False
                return not failed

            done = _recheck_done(done, 0)

            # Follow-up react rounds: steering + look_full + stuck-loop zoom recovery + 5ms settle + Delta-ROI
            round_idx = 0
            no_change_streak = 0
            while (not done or self._steer_event.is_set() or done_flag["look_full"]) and not self.cancel_event.is_set() and round_idx < self.max_react_rounds:
                round_idx += 1
                steers = self._drain_steers() if self._steer_event.is_set() or not self._steer_queue.empty() else []
                wants_full = bool(done_flag.get("look_full"))
                done_flag["look_full"] = False
                recovery_zoom = False

                if steers:
                    steer_text = "; ".join(steers)
                    metrics["steers"].append(steer_text)
                    _publish_hologram_reflex("working", "STEERED", steer_text[:80])
                    executor.flush_pending()
                    done_flag["done"] = False
                    done = False
                    executor._q.join()
                    prev_exec = executor.executed_count
                    snap = self._get_snapshot(ws, wait=False, use_prefetch=False)
                elif wants_full:
                    executor._q.join()
                    prev_exec = executor.executed_count
                    snap = self._get_snapshot(ws, wait=False, use_prefetch=False, foveate=False)
                else:
                    executor._q.join()
                    acted_last_round = executor.executed_count > prev_exec
                    prev_exec = executor.executed_count
                    snap = self._get_snapshot(ws, wait=True, max_wait_ms=(220.0 if acted_last_round else 60.0), roi_crop=True)
                    if snap is not None and not snap.get("changed") and acted_last_round:
                        no_change_streak += 1
                        if no_change_streak >= 2 and executor.last_click_xy is not None:
                            zsnap = self._get_snapshot(ws, wait=False, use_prefetch=False, zoom_xy=executor.last_click_xy)
                            if zsnap is not None:
                                snap = zsnap
                                recovery_zoom = True
                                metrics["recoveries"] += 1
                                no_change_streak = 0
                                _log(f"stuck-loop recovery: zoomed 960x640 around {executor.last_click_xy}")
                    else:
                        no_change_streak = 0

                if self.cancel_event.is_set():
                    break
                if steers:
                    settled.clear()  # a correction may well mean "do that one again"
                elif snap is not None and snap.get("changed"):
                    settled[:] = executor.delivered
                roi = None
                if snap is not None:
                    cur_cancel_seq = int(snap.get("cancel_seq") or self._last_daemon_cancel_seq)
                    cur_takeover_seq = int(snap.get("takeover_seq") or self._last_daemon_takeover_seq)
                    if cur_takeover_seq > self._last_daemon_takeover_seq:
                        self._last_daemon_takeover_seq = cur_takeover_seq
                        takeover_flag["reason"] = "daemon_takeover"
                        self.cancel_event.set()
                        _log("goal cancelled by human takeover (double-Esc / takeover)")
                        break
                    if cur_cancel_seq > self._last_daemon_cancel_seq:
                        self._last_daemon_cancel_seq = cur_cancel_seq
                        self.cancel_event.set()
                        _log("goal cancelled by daemon / open_palm_stop")
                        break
                    ui_ctx, controls_by_id = _format_snapshot_context(snap)
                    state_ref["by_id"] = controls_by_id
                    state_ref["scale_x"] = float(snap.get("scale_x") or 1.0)
                    state_ref["scale_y"] = float(snap.get("scale_y") or 1.0)
                    roi = snap.get("roi")
                    if isinstance(roi, list) and len(roi) == 4:
                        state_ref["offset_x"] = int(roi[0])
                        state_ref["offset_y"] = int(roi[1])
                        state_ref["cropped"] = True
                        metrics["roi_crops"] += 1
                    else:
                        state_ref["cropped"] = False
                        state_ref["offset_x"] = 0
                        state_ref["offset_y"] = 0
                    img_b64 = snap.get("image_b64") if (snap.get("changed") or steers or wants_full or recovery_zoom) else None
                    sw = int(snap.get("send_w") or DISPLAY_W)
                    sh = int(snap.get("send_h") or DISPLAY_H)
                else:
                    ui_ctx = ""
                    img_b64 = None

                # Fold earlier screenshots out of hot prefix so Barbatos KV snapshot grows every round
                for m in messages:
                    c = m.get("content")
                    if isinstance(c, list) and any(p.get("type") == "image_url" for p in c):
                        keep = [p.get("text", "") for p in c if p.get("type") == "text"]
                        digest = "[earlier screenshot folded]"
                        if keep:
                            digest += "\n" + "\n".join(keep)
                        m["content"] = [{"type": "text", "text": digest}]

                messages.append({"role": "assistant", "content": "".join(assistant_buffer)})
                if steers:
                    msg_txt = (
                        f"User interrupted mid-task with a correction: \"{'; '.join(steers)}\"\n"
                        f"Fresh screen ({sw}x{sh}). Immediately adapt to this instruction and continue, or emit `done`."
                    )
                elif wants_full:
                    msg_txt = f"Full panoramic display ({sw}x{sh}). Locate the target across all monitors and continue, or emit `done`."
                elif recovery_zoom and isinstance(roi, list) and len(roi) == 4:
                    msg_txt = (
                        f"RECOVERY ZOOM ({sw}x{sh} cropped from {roi[0]},{roi[1]} size {roi[2]}x{roi[3]}): "
                        f"Previous clicks had no visual effect. Do NOT repeat the same pixel — use `click_target <desc>`, "
                        f"`click_id N`, a corrected coordinate in this zoomed view, or a hotkey."
                    )
                elif not img_b64:
                    msg_txt = "The screen has not visibly changed. If the goal is complete emit `done`, otherwise try `click_target <desc>` or a different action."
                elif isinstance(roi, list) and len(roi) == 4:
                    msg_txt = (
                        f"Updated region ONLY ({sw}x{sh} cropped from offset {roi[0]},{roi[1]} size {roi[2]}x{roi[3]}). "
                        f"Pixel `click <x> <y>` coordinates are relative to this crop; `click_id N` uses full screen. "
                        f"Continue with the next action line, or `done` if finished."
                    )
                else:
                    msg_txt = f"The screen updated ({sw}x{sh}). Continue with the next action line, or `done` if finished."
                if failed:
                    msg_txt = (
                        "These actions FAILED: "
                        + "; ".join(f"{r['cmd']} ({r['error']})" for r in failed[:4])
                        + ". Try another way.\n" + msg_txt
                    )
                    failed = []
                if settled and not allow_repeats:
                    msg_txt = (
                        "Already delivered, do not repeat: "
                        + "; ".join(_payload_str(p) + (f" ({p['target_text']})" if p.get("target_text") and "x" in p else "") for p in settled[-6:])
                        + ". If that completes the goal, emit `done` now.\n" + msg_txt
                    )
                if ui_ctx:
                    msg_txt += f"\n\n{ui_ctx}"

                if not img_b64:
                    messages.append({"role": "user", "content": msg_txt})
                else:
                    messages.append({
                        "role": "user",
                        "content": [
                            {"type": "text", "text": msg_txt},
                            {"type": "image_url", "image_url": {"url": "data:image/jpeg;base64," + img_b64}},
                        ],
                    })
                assistant_buffer = []
                metrics["rounds"] += 1
                n_before = len(executor.results)
                skipped["n"] = 0
                content, t_first, t_total = self._stream(messages, max_tokens=192, on_line=filtered_on_line, early_exit=done_flag)
                assistant_buffer.append(content)
                done = _recheck_done(done_flag["done"], n_before)
                if not done and skipped["n"] and not self._steer_event.is_set():
                    executor._q.join()
                    if len(executor.results) == n_before:
                        # Nothing new to do: the model only proposed what is already done.
                        done = done_flag["done"] = True
        finally:
            guard_stop.set()
            if guard_thread is not None:
                guard_thread.join(timeout=0.5)
            executor.drain_and_close()
            if eyes is not None:
                eyes.set_active(False)
            self.active_goal = None

        metrics["actions"] = executor.results
        metrics["cancelled"] = self.cancel_event.is_set()
        metrics["takeover"] = bool(takeover_flag.get("reason"))
        if takeover_flag.get("reason"):
            metrics["takeover_reason"] = takeover_flag["reason"]
        metrics["not_found"] = done_flag["missing"]
        metrics["done"] = done_flag["done"] and not done_flag["missing"]
        metrics["wall_ms"] = round(_now_ms() - t_goal_start, 1)
        if metrics["actions"]:
            metrics["first_action_ms"] = round(metrics["actions"][0]["at_ms"] - t_goal_start, 1)
        # Record successful semantic trajectories into Ghosthand Muscle Memory for <15ms future replay!
        if metrics["done"] and not metrics["cancelled"] and not metrics["steers"] and eff_mode != "coach" and executor.payloads and all(r["ok"] for r in executor.results):
            metrics["macro_recorded"] = self.macros.record(ws, active_app, goal, executor.payloads)
        if metrics["cancelled"]:
            _publish_hologram_reflex("idle", "PAUSED (TAKEOVER)" if metrics["takeover"] else "CANCELLED", goal[:80])
        elif metrics["not_found"]:
            _publish_hologram_reflex("idle", "NOT FOUND", goal[:80])
        elif metrics["done"]:
            _publish_hologram_reflex("idle", f"DONE ({metrics['wall_ms']:.0f}ms)", goal[:80], celebrate=True)
        self.last_goal_metrics = metrics
        return metrics


# --------------------------------------------------------------------------- #
#  Control server: feed goals while the resident loop runs
# --------------------------------------------------------------------------- #
class _ControlHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    disable_nagle_algorithm = True

    def log_message(self, fmt, *args):  # silence default logging
        pass

    def _send(self, code: int, obj: dict) -> None:
        body = json.dumps(obj).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        eyes = self.server.eyes
        reflex = getattr(self.server, "reflex", None)
        if self.path == "/status":
            self._send(200, {
                "ok": True,
                "active_goal": reflex.active_goal if reflex else None,
                "active_mode": reflex.active_mode if reflex else None,
                "workspace": eyes.workspace,
                "idle_paused": not eyes.is_active,
                "session_warmed": reflex.session_warmed if reflex else False,
                "last_warm_ms": reflex.last_warm_ms if reflex else 0.0,
                "last_prewarm_ms": reflex.last_prewarm_ms if reflex else 0.0,
                "model_max_side": reflex.model_max_side if reflex else DISPLAY_W,
                "react_max_side": reflex.react_max_side if reflex else DISPLAY_W,
                "last_goal_metrics": reflex.last_goal_metrics if reflex else None,
                "macros": reflex.macros.summary() if reflex else None,
                "frames_seen": eyes.frames_seen,
                "frames_changed": eyes.frames_changed,
                "salient_age_ms": (_now_ms() - eyes.salient_ms) if eyes.salient_ms else None,
            })
        elif self.path == "/macros":
            self._send(200, {"ok": True, **(reflex.macros.summary() if reflex else {"count": 0})})
        else:
            self._send(404, {"error": "not found"})

    def do_POST(self):
        if self.path == "/goal":
            length = int(self.headers.get("Content-Length") or 0)
            try:
                body = json.loads(self.rfile.read(length) or b"{}")
                goal = str(body.get("text") or body.get("goal") or "").strip()
                workspace = str(body.get("workspace") or "ghost").strip().lower()
                if workspace not in ("ghost", "desktop"):
                    workspace = "ghost"
                raw_mode = body.get("mode")
                mode = str(raw_mode).strip().lower() if raw_mode else ("background" if workspace == "ghost" else "drive")
                if mode not in ("drive", "background", "coach"):
                    mode = "background" if workspace == "ghost" else "drive"
            except Exception:
                goal = ""
                workspace = "ghost"
                mode = "background"
            if not goal:
                self._send(400, {"error": "need text"})
                return
            self.server.goal_queue.put((goal, workspace, mode, bool(body.get("skip_fast"))))  # type: ignore[attr-defined]
            self._send(200, {"ok": True, "queued": goal, "workspace": workspace, "mode": mode})
        elif self.path == "/prewarm":
            length = int(self.headers.get("Content-Length") or 0)
            try:
                ws = str(json.loads(self.rfile.read(length) or b"{}").get("workspace") or "ghost").lower()
            except (ValueError, AttributeError):
                ws = "ghost"
            reflex = getattr(self.server, "reflex", None)
            if reflex is not None and ws in ("ghost", "desktop"):
                threading.Thread(target=reflex.prewarm_screen, args=(ws,), daemon=True, name="screen-prewarm").start()
            self._send(200, {"ok": True})
        elif self.path == "/steer":
            length = int(self.headers.get("Content-Length") or 0)
            try:
                body = json.loads(self.rfile.read(length) or b"{}")
                steer_text = str(body.get("text") or body.get("steer") or "").strip()
            except Exception:
                steer_text = ""
            if not steer_text:
                self._send(400, {"ok": False, "error": "need text"})
                return
            reflex = getattr(self.server, "reflex", None)
            if reflex is not None and reflex.steer(steer_text):
                self._send(200, {"ok": True, "steered": True, "text": steer_text, "active_goal": reflex.active_goal})
            else:
                self._send(409, {"ok": False, "steered": False, "error": "no active goal"})
        elif self.path == "/macros/clear":
            reflex = getattr(self.server, "reflex", None)
            cleared = reflex.macros.clear() if reflex is not None else 0
            self._send(200, {"ok": True, "cleared": cleared})
        elif self.path == "/cancel":
            reflex = getattr(self.server, "reflex", None)
            if reflex is not None:
                reflex.cancel()
            q = getattr(self.server, "goal_queue", None)
            drained = 0
            if q is not None:
                while not q.empty():
                    try:
                        q.get_nowait()
                        drained += 1
                    except queue.Empty:
                        break
            self._send(200, {"ok": True, "cancelled": True, "drained": drained})
        else:
            self._send(404, {"error": "not found"})


# --------------------------------------------------------------------------- #
#  Entry points
# --------------------------------------------------------------------------- #
def _make_eyes(args, *, idle_gate: bool = False) -> Eyes:
    return Eyes(daemon_url=args.daemon, fps=args.fps, change_threshold=args.threshold, idle_gate=idle_gate)


def resident(args) -> int:
    eyes = _make_eyes(args, idle_gate=True)
    reflex = ReflexLoop(
        args.daemon,
        args.model,
        args.model_name,
        max_react_rounds=args.max_react_rounds,
        session_id=args.session,
        model_max_side=args.model_max_side,
        react_max_side=args.react_max_side,
    )

    server = ThreadingHTTPServer(("127.0.0.1", args.control_port), _ControlHandler)
    server.reflex = reflex  # type: ignore[attr-defined]
    server.eyes = eyes  # type: ignore[attr-defined]
    server.goal_queue = queue.Queue()  # type: ignore[attr-defined]

    def serve():
        server.serve_forever()

    srv_thread = threading.Thread(target=serve, daemon=True, name="control")
    srv_thread.start()

    # Pre-warm Barbatos KV session on startup (and keep warm lazily if idle > 180s)
    stop_warm = threading.Event()
    def _warm_loop():
        reflex.warm_session()
        while not stop_warm.wait(timeout=180.0):
            if reflex.active_goal is None:
                reflex.warm_session()
    threading.Thread(target=_warm_loop, daemon=True, name="kv-warm").start()

    _log(
        f"resident on control port {args.control_port} "
        f"(zero-poll server snapshots {args.model_max_side}/{args.react_max_side}, TCP_NODELAY, session={args.session!r})"
    )

    def _handle_term(*_a):
        reflex.cancel()
        stop_warm.set()
        server.goal_queue.put(None)  # type: ignore[attr-defined]

    signal.signal(signal.SIGTERM, _handle_term)

    try:
        while True:
            item = server.goal_queue.get()  # type: ignore[attr-defined]
            if item is None:
                break
            skip_fast = False
            if isinstance(item, tuple) and len(item) == 4:
                goal, ws, mode, skip_fast = item
            elif isinstance(item, tuple) and len(item) == 3:
                goal, ws, mode = item
            elif isinstance(item, tuple) and len(item) == 2:
                goal, ws, mode = item[0], item[1], None
            else:
                goal, ws, mode = str(item), "ghost", None
            _log(f"goal [{ws}/{mode or 'auto'}]: {goal!r}")
            try:
                metrics = reflex.run_goal(goal, eyes, workspace=ws, mode=mode, skip_fast=skip_fast)
            except Exception as exc:
                _log(f"goal failed: {exc!r}")
                continue
            _log(
                f"goal finished: done={metrics.get('done')} bypass={metrics.get('tier0_bypass')} "
                f"cancelled={metrics.get('cancelled')} rounds={metrics['rounds']} "
                f"actions={len(metrics['actions'])} wall={metrics.get('wall_ms', 0):.1f}ms"
            )
    except KeyboardInterrupt:
        _log("interrupted; shutting down")
    finally:
        stop_warm.set()
        server.shutdown()
    return 0


def once(args) -> int:
    eyes = _make_eyes(args)
    stop = threading.Event()
    t = threading.Thread(target=eyes.run, args=(stop,), daemon=True)
    t.start()
    time.sleep(0.5)  # let the eyes grab a frame
    reflex = ReflexLoop(args.daemon, args.model, args.model_name, max_react_rounds=args.max_react_rounds)
    metrics = reflex.run_goal(args.once, eyes)
    stop.set()
    print(json.dumps(metrics, indent=2))
    return 0


def bench(args) -> int:
    """Compare the streaming reflex loop against a traditional turn-based loop over several trials."""
    import statistics

    goal = args.bench
    trials = args.bench_trials
    eyes = _make_eyes(args)
    stop = threading.Event()
    t = threading.Thread(target=eyes.run, args=(stop,), daemon=True)
    t.start()
    time.sleep(0.5)

    reflex = ReflexLoop(args.daemon, args.model, args.model_name, max_react_rounds=args.max_react_rounds)
    turn = TurnBasedLoop(args.model, args.model_name, args.daemon)

    stream_first, stream_wall = [], []
    turn_first, turn_wall = [], []
    for i in range(trials):
        _log(f"trial {i + 1}/{trials}: streaming reflex")
        t0 = time.time()
        m = reflex.run_goal(goal, eyes)
        stream_wall.append((time.time() - t0) * 1000)
        if m.get("first_action_ms") is not None:
            stream_first.append(m["first_action_ms"])

        _log(f"trial {i + 1}/{trials}: turn-based")
        t0 = time.time()
        tm = turn.run_goal(goal, eyes, max_turns=args.max_react_rounds)
        turn_wall.append((time.time() - t0) * 1000)
        if tm.get("first_action_ms") is not None:
            turn_first.append(tm["first_action_ms"])

    stop.set()

    def med(xs):
        return statistics.median(xs) if xs else float("nan")

    sf, tf = med(stream_first), med(turn_first)
    sw, tw = med(stream_wall), med(turn_wall)
    print("\n=== Ghosthand streaming loop vs traditional turn-based loop ===")
    print(f"goal: {goal}   ({trials} trials each, median)")
    print(f"streaming reflex : goal->first action {sf:7.1f} ms | total wall {sw:7.1f} ms")
    print(f"turn-based       : goal->first action {tf:7.1f} ms | total wall {tw:7.1f} ms")
    if sf == sf and tf == tf and sf > 0:  # not nan
        print(f"speedup to first action: {tf / sf:.2f}x")
    print("speed is in the loop, not the model.")
    return 0


class TurnBasedLoop:
    """The traditional structure, for a fair benchmark: screenshot -> model
    writes a whole reply (non-streaming) -> action runs -> repeat.
    """

    def __init__(self, model_url: str, model_name: str, daemon_url: str):
        self.url = model_url.rstrip("/") + "/v1/chat/completions"
        self.daemon_url = daemon_url.rstrip("/")
        self.model = model_name
        self._session = requests.Session()
        self._ghosthand_headers = ghosthand_auth_headers()

    def run_goal(self, goal: str, eyes: Eyes, max_turns: int) -> dict:
        metrics = {"turns": 0, "actions": [], "started_ms": _now_ms()}
        messages = [{"role": "system", "content": SYSTEM_PROMPT}]
        for _ in range(max_turns):
            frame = eyes.take_salient()
            if frame and frame[0]:
                messages.append({"role": "user", "content": [
                    {"type": "image_url", "image_url": {"url": "data:image/jpeg;base64," + base64.b64encode(frame[0]).decode()}},
                    {"type": "text", "text": f"Goal: {goal}\n\nGive the next action line only."},
                ]})
            else:
                messages.append({"role": "user", "content": f"Goal: {goal}\n\nGive the next action line only."})
            metrics["turns"] += 1
            # Traditional loop: let the model reason before acting, exactly like a standard
            # turn-based computer-use agent (the teardown's "traditional" baseline).
            body = {"model": self.model, "stream": False, "temperature": 0.2, "max_tokens": 512, "messages": messages}
            try:
                r = self._session.post(self.url, json=body, timeout=120.0)
                text = (r.json().get("choices") or [{}])[0].get("message", {}).get("content", "") or ""
            except Exception as exc:
                _log(f"turn error {exc!r}")
                break
            messages.append({"role": "assistant", "content": text})
            done = False
            _lines: list = []
            _f = ToolCallFilter(_lines.append)
            for _rl in text.split("\n"):
                _f.feed(_rl)
            for raw_line in _lines:
                for payload in parse_commands(raw_line):
                    if payload.get("__done__"):
                        done = True
                        break
                    if payload.get("__skip__"):
                        continue
                    result = execute_action(self.daemon_url, payload)
                    metrics["actions"].append({"cmd": raw_line.strip(), "exec_ms": result.get("status"), "at_ms": _now_ms()})
                    _log(f"turn action -> {raw_line.strip()!r} ({result.get('status')})")
                if done:
                    break
            if done:
                break
        if metrics["actions"]:
            metrics["first_action_ms"] = metrics["actions"][0]["at_ms"] - metrics["started_ms"]
        return metrics


def continuous(args) -> int:
    """Continuous reflex loop with a warm Barbatos session.

    Runs one goal through the hot streaming loop while reporting, per react round,
    how many prompt tokens were served from the warm KV prefix (`cached_tokens`)
    versus prefilled fresh. This is the provider-side proof that the loop is
    continuous: the session key keeps the conversation prefix resident, so
    each round only pays to prefill the newest frame's tokens.
    """
    import json as _json

    eyes = _make_eyes(args)
    stop = threading.Event()
    t = threading.Thread(target=eyes.run, args=(stop,), daemon=True)
    t.start()
    time.sleep(0.5)

    reflex = ReflexLoop(args.daemon, args.model, args.model_name,
                        max_react_rounds=args.max_react_rounds,
                        session_id=args.session)
    _log(f"continuous reflex loop; warm session id={reflex.session_id!r}")

    # Seed one frame so round 1 has a screen to send.
    frame = eyes.take_salient()
    if frame is None:
        frame = reflex._fetch_frame()

    messages = [{"role": "system", "content": SYSTEM_PROMPT}]
    if frame[0]:
        messages.append({"role": "user", "content": [
            {"type": "image_url", "image_url": {"url": "data:image/jpeg;base64," + base64.b64encode(frame[0]).decode()}},
            {"type": "text", "text": f"Goal: {args.continuous}\n\nExecute it. One action per line. Emit `done` when finished."},
        ]})
    else:
        messages.append({"role": "user", "content": f"Goal: {args.continuous}\n\nNo screen available. Emit `done`."})

    done_flag = {"done": False}
    round_reports = []

    def on_line(line: str) -> None:
        for payload in parse_commands(line):
            if payload.get("__done__"):
                done_flag["done"] = True
                _log("model emitted `done`")
                return
            if payload.get("__skip__"):
                continue
            result = execute_action(reflex.daemon_url, payload)
            _log(f"action -> {line.strip()!r} ({result.get('status')})")

    _filter = ToolCallFilter(on_line)

    def stream_round(msgs, max_tokens):
        return reflex._stream(msgs, max_tokens=max_tokens, on_line=_filter.feed)

    # Round 1
    content, t_first, t_total = stream_round(messages, 512)
    messages.append({"role": "assistant", "content": content})
    round_reports.append(_round_usage(reflex, messages[-2], t_first, t_total))

    # Follow-up react rounds, each appending the newest salient frame.
    # With --demo-rounds N we force exactly N total rounds (ignoring `done`) so the
    # warm-prefix reuse across turns is observable even for a one-shot goal.
    if args.demo_rounds > 0:
        followup = max(args.demo_rounds - 1, 0)
        ignore_done = True
    else:
        followup = args.max_react_rounds - 1
        ignore_done = False
    for _ in range(followup):
        if not ignore_done and done_flag["done"]:
            break
        # Fold earlier screenshots out of the hot prefix: Barbatos only snapshots
        # text-only prefixes (image tokens never enter a snapshot), so accumulated
        # frames would pin cached_tokens to the system prompt and force a full
        # re-prefill every round. Keeping only the newest frame as a real image
        # lets the conversation prefix snapshot and cache grow round over round.
        for m in messages:
            c = m.get("content")
            if isinstance(c, list) and any(p.get("type") == "image_url" for p in c):
                keep = [p.get("text", "") for p in c if p.get("type") == "text"]
                digest = "[earlier screenshot folded]"
                if keep:
                    digest += "\n" + "\n".join(keep)
                m["content"] = [{"type": "text", "text": digest}]
        frame = eyes.take_salient()
        if frame and frame[0]:
            messages.append({"role": "user", "content": [
                {"type": "text", "text": "The screen updated after your last action. Continue with the next action line, or `done` if finished."},
                {"type": "image_url", "image_url": {"url": "data:image/jpeg;base64," + base64.b64encode(frame[0]).decode()}},
            ]})
        else:
            messages.append({"role": "user", "content": "The screen has not visibly changed. If the goal is complete emit `done`, otherwise emit the next action line."})
        content, t_first, t_total = stream_round(messages, 256)
        messages.append({"role": "assistant", "content": content})
        round_reports.append(_round_usage(reflex, messages[-2], t_first, t_total))

    stop.set()

    _log("continuous loop finished; per-round warm-prefix usage:")
    for i, rep in enumerate(round_reports, 1):
        _log(f"  round {i}: prompt_tokens={rep['prompt_tokens']} cached_tokens={rep['cached_tokens']} "
             f"fresh_prefill={rep['fresh_prefill']} first_token_ms={rep['first_token_ms']:.1f} stream_ms={rep['stream_ms']:.1f}")
    total_cached = sum(r["cached_tokens"] for r in round_reports)
    total_prompt = sum(r["prompt_tokens"] for r in round_reports)
    if total_prompt:
        _log(f"  warm-prefix hit rate: {total_cached}/{total_prompt} prompt tokens served from the resident session")
    return 0


def _round_usage(reflex: ReflexLoop, last_user_msg, t_first: float, t_total: float) -> dict:
    """Read the warm-prefix accounting captured from the streaming response.

    Barbatos reports cached_tokens in the usage block of the final stream chunk;
    `_stream` stashes it on `reflex._last_usage`, so no extra probe call is needed.
    """
    u = getattr(reflex, "_last_usage", None) or {}
    details = u.get("prompt_tokens_details") or {}
    return {
        "prompt_tokens": u.get("prompt_tokens", 0),
        "cached_tokens": details.get("cached_tokens", 0),
        "fresh_prefill": max(u.get("prompt_tokens", 0) - details.get("cached_tokens", 0), 0),
        "first_token_ms": t_first,
        "stream_ms": t_total,
    }


def main() -> int:
    p = argparse.ArgumentParser(description="Ghosthand streaming reflex loop prototype")
    p.add_argument("--daemon", default=DAEMON_URL_DEFAULT, help="Ghosthand daemon base URL")
    p.add_argument("--model", default=MODEL_URL_DEFAULT, help="Barbatos OpenAI-compatible base URL")
    p.add_argument("--model-name", default=MODEL_NAME_DEFAULT)
    p.add_argument("--fps", type=float, default=12.0, help="eyes sampling rate")
    p.add_argument("--threshold", type=float, default=6.0, help="mean-abs gray delta to count a frame as changed")
    p.add_argument("--max-react-rounds", type=int, default=6)
    p.add_argument("--bench-trials", type=int, default=3, help="trials per loop in --bench")
    p.add_argument("--control-port", type=int, default=8771)
    p.add_argument("--model-max-side", type=int, default=1280, help="max image edge for Round 1 VLM prefill (default 1280)")
    p.add_argument("--react-max-side", type=int, default=960, help="max image edge for follow-up react rounds (default 960)")
    p.add_argument("--session", default="ghosthand-reflex", help="Barbatos warm-session key (X-Basalt-Session)")
    p.add_argument("--demo-rounds", type=int, default=0, metavar="N",
                   help="in --continuous, force exactly N react rounds (ignoring `done`) to demonstrate warm-prefix reuse across turns")
    g = p.add_mutually_exclusive_group(required=True)
    g.add_argument("--resident", action="store_true", help="run resident, accept goals via HTTP")
    g.add_argument("--once", metavar="GOAL", help="run a single goal and exit")
    g.add_argument("--bench", metavar="GOAL", help="benchmark streaming vs turn-based on one goal")
    g.add_argument("--continuous", metavar="GOAL", help="run a continuous reflex loop with a warm session and report per-round prefix usage")
    args = p.parse_args()

    if args.resident:
        return resident(args)
    if args.once:
        return once(args)
    if args.continuous:
        return continuous(args)
    return bench(args)


if __name__ == "__main__":
    sys.exit(main())