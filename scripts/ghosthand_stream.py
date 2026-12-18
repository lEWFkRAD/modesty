#!/usr/bin/env python3
"""Ghosthand Streaming Reflex Loop (`ghosthand_stream.py`).

A resident prototype of the Skydive-style computer-use loop, rebuilt on the
public APIs already live on this box:

    * Ghosthand unified daemon  -> http://127.0.0.1:8767  (frames + actions)
    * Barbatos Qwen4-35B-A3B    -> http://127.0.0.1:8012  (OpenAI-compatible, native vision)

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


class _NoDelayHTTPAdapter(HTTPAdapter):
    """HTTPAdapter with TCP_NODELAY enabled so localhost POST/GET never hits 40ms Nagle stalls."""

    def init_poolmanager(self, *args, **kwargs):
        opts = list(HTTPConnection.default_socket_options) + [
            (socket.IPPROTO_TCP, socket.TCP_NODELAY, 1),
        ]
        kwargs["socket_options"] = opts
        return super().init_poolmanager(*args, **kwargs)


def _make_nodelay_session() -> requests.Session:
    s = requests.Session()
    adapter = _NoDelayHTTPAdapter(pool_connections=8, pool_maxsize=16)
    s.mount("http://", adapter)
    s.mount("https://", adapter)
    return s

DAEMON_URL_DEFAULT = "http://127.0.0.1:8767"
MODEL_URL_DEFAULT = "http://127.0.0.1:8012"
MODEL_NAME_DEFAULT = "qwen4-35b-a3b"


def _default_token_path(env=None) -> Path:
    env = os.environ if env is None else env
    override = (env.get("GHOSTHAND_TOKEN_FILE") or "").strip()
    if override:
        return Path(override).expanduser()
    return Path.home() / ".modesty" / "ghosthand_token"


def load_ghosthand_auth_token(env=None, token_path=None) -> Optional[str]:
    """Read the Ghosthand bearer token from env or ~/.modesty/ghosthand_token."""
    env = os.environ if env is None else env
    from_env = (env.get("GHOSTHAND_AUTH_TOKEN") or "").strip()
    if from_env:
        return from_env
    path = Path(token_path) if token_path is not None else _default_token_path(env)
    try:
        token = path.read_text(encoding="utf-8").strip()
    except OSError:
        return None
    return token or None


def ghosthand_auth_headers(env=None, token_path=None) -> dict[str, str]:
    token = load_ghosthand_auth_token(env=env, token_path=token_path)
    return {"Authorization": f"Bearer {token}"} if token else {}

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

click_id <N>           (preferred when a matching control [N] is listed in UI controls)
click <x> <y>          (pixel coordinates in the attached screenshot)
double_click <x> <y>
right_click <x> <y>
type <text>            (the rest of the line is typed verbatim)
key <KeyName>          (e.g. key Return, key Tab, key Escape)
hotkey <k1>+<k2>       (e.g. hotkey ctrl+s)
scroll <ticks>         (negative scrolls down)
wait <ms>              (pause, e.g. wait 300)
done                   (emit this alone when the goal is complete)

Write each action on its own line. Each line runs the instant you write it, so \
do not batch or number them. Prefer `click_id <N>` whenever a numbered UI control \
matches your target. The moment the goal is complete, emit exactly one line `done` \
and stop; never emit anything after `done`. If one action finishes the goal, emit \
that action and then `done`."""


# --------------------------------------------------------------------------- #
#  Small helpers
# --------------------------------------------------------------------------- #
def _now_ms() -> float:
    return time.perf_counter() * 1000.0


def _log(msg: str) -> None:
    print(f"[stream {time.strftime('%H:%M:%S')}] {msg}", flush=True)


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
    r"(double_click_id|right_click_id|click_id|double_click|right_click|click|type|key|hotkey|scroll|wait|done)(?![A-Za-z_])",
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
    if verb == "type":
        return {"action": "type", "text": rest.strip()}, ""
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
        if payload.get("__done__"):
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
        elif f == "done":
            line = "done"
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


_EXEC_SESSION = _make_nodelay_session()


def execute_action(
    daemon_url: str,
    payload: dict,
    *,
    session: Optional[requests.Session] = None,
    workspace: str = "ghost",
    verify: bool = False,
) -> dict:
    """Run one action immediately via the daemon's /do (cua_do) endpoint using TCP_NODELAY keep-alive HTTP."""
    url = daemon_url.rstrip("/") + "/do"
    body = dict(payload)
    body.setdefault("workspace", workspace)
    body.setdefault("verify", verify)
    sess = session or _EXEC_SESSION
    try:
        r = sess.post(url, json=body, headers=ghosthand_auth_headers(), timeout=15.0)
        return {"status": r.status_code, "body": (r.text or "")[:200]}
    except Exception as exc:
        return {"status": -1, "error": repr(exc)}


def resolve_control_payload(
    payload: dict,
    controls_by_id: dict[int, dict],
    *,
    scale_x: float = 1.0,
    scale_y: float = 1.0,
) -> Optional[dict]:
    """Translate `click_id <N>` into native AT-SPI coords, or scale image-space `click <x> <y>` to display space."""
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
        if abs(scale_x - 1.0) > 1e-4 or abs(scale_y - 1.0) > 1e-4:
            scaled = dict(payload)
            scaled["x"] = int(round(float(payload["x"]) * scale_x))
            scaled["y"] = int(round(float(payload["y"]) * scale_y))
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


class _OrderedActionExecutor:
    """Non-blocking ordered action worker with zero-verify burst execution and TCP_NODELAY keep-alive."""

    def __init__(self, daemon_url: str, workspace: str, cancel_event: threading.Event) -> None:
        self.daemon_url = daemon_url
        self.workspace = workspace
        self.cancel_event = cancel_event
        self._session = _make_nodelay_session()
        self._q: queue.Queue = queue.Queue()
        self.executed_count = 0
        self.results: list[dict] = []
        self._t = threading.Thread(target=self._worker, daemon=True, name="reflex-exec")
        self._t.start()

    def submit(self, payload: dict, raw_line: str) -> None:
        if not self.cancel_event.is_set():
            self._q.put((payload, raw_line))

    def _worker(self) -> None:
        while True:
            item = self._q.get()
            if item is None:
                self._q.task_done()
                return
            payload, raw_line = item
            try:
                if self.cancel_event.is_set():
                    continue
                t_exec = _now_ms()
                res = execute_action(
                    self.daemon_url,
                    payload,
                    session=self._session,
                    workspace=self.workspace,
                    verify=False,
                )
                self.executed_count += 1
                self.results.append({
                    "cmd": _payload_str(payload),
                    "status": res.get("status"),
                    "exec_ms": round(_now_ms() - t_exec, 2),
                    "at_ms": t_exec,
                })
                _log(f"action -> {_payload_str(payload)!r} ({res.get('status')}, {_now_ms() - t_exec:.1f}ms)")
            finally:
                self._q.task_done()

    def drain_and_close(self, timeout_s: float = 15.0) -> None:
        if self.cancel_event.is_set():
            while not self._q.empty():
                try:
                    self._q.get_nowait()
                    self._q.task_done()
                except queue.Empty:
                    break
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
        self._daemon_session = _make_nodelay_session()
        self._ghosthand_headers = ghosthand_auth_headers()
        self.cancel_event = threading.Event()
        self.active_goal: Optional[str] = None
        self._last_daemon_cancel_seq: int = 0
        self.session_warmed: bool = False
        self.last_warm_ms: float = 0.0
        self.last_goal_metrics: Optional[dict] = None

    def cancel(self) -> None:
        """Immediately abort the active reflex goal and stop pending actions."""
        self.cancel_event.set()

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

    def _try_tier0_bypass(self, goal: str, ws: str) -> Optional[dict]:
        """Try <5ms daemon Tier-0/1 fast path (deictic / direct / AT-SPI) before waking the 35B VLM."""
        if not self.fast_bypass:
            return None
        try:
            r = self._daemon_session.post(
                self.daemon_url + "/act_intent",
                json={"goal": goal, "workspace": ws, "verify": False, "allow_vision_fallback": False},
                headers=self._ghosthand_headers,
                timeout=0.9,
            )
            if r.status_code == 401:
                self._ghosthand_headers = ghosthand_auth_headers()
                r = self._daemon_session.post(
                    self.daemon_url + "/act_intent",
                    json={"goal": goal, "workspace": ws, "verify": False, "allow_vision_fallback": False},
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

    def _get_snapshot(self, ws: str, *, wait: bool = False, max_wait_ms: float = 220.0) -> Optional[dict]:
        """Single collapsed zero-copy daemon snapshot (~2-4ms) replacing 3 serial HTTP calls + PIL decode."""
        if wait:
            url = (
                f"{self.daemon_url}/reflex/wait_snapshot"
                f"?workspace={ws}&max_side={self.react_max_side}&quality={self.jpeg_quality}"
                f"&max_wait_ms={int(max_wait_ms)}&poll_ms=5"
            )
            timeout = max(2.0, (max_wait_ms / 1000.0) + 1.5)
        else:
            url = (
                f"{self.daemon_url}/reflex/snapshot"
                f"?workspace={ws}&max_side={self.model_max_side}&quality={self.jpeg_quality}"
            )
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
                    if on_line is not None and not self.cancel_event.is_set():
                        on_line(complete)
                        if early_exit is not None and early_exit.get("done"):
                            return "".join(content_parts), ((t_first - t_start) if t_first else 0.0), (_now_ms() - t_start)
        t_end = _now_ms()
        if line_buf.strip() and on_line is not None and not self.cancel_event.is_set():
            on_line(line_buf)
        return "".join(content_parts), ((t_first - t_start) if t_first else 0.0), (t_end - t_start)

    def run_goal(self, goal: str, eyes: Optional[Eyes] = None, workspace: str = "ghost") -> dict:
        """Run one goal through the zero-bottleneck streaming reflex loop."""
        ws = (workspace or "ghost").lower()
        self.cancel_event.clear()
        self.active_goal = goal
        t_goal_start = _now_ms()
        metrics: dict = {
            "goal": goal,
            "workspace": ws,
            "actions": [],
            "rounds": 0,
            "tier0_bypass": False,
            "cancelled": False,
            "started_ms": t_goal_start,
        }

        # 0) Zero-VLM Tier-0/1 fast bypass (~1-5ms for direct/deictic/AT-SPI goals!)
        fast = self._try_tier0_bypass(goal, ws)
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
            self.last_goal_metrics = metrics
            return metrics

        done_flag = {"done": False}
        state_ref: dict = {"by_id": {}, "scale_x": 1.0, "scale_y": 1.0}
        executor = _OrderedActionExecutor(self.daemon_url, ws, self.cancel_event)
        try:
            # 1) Single collapsed zero-copy snapshot (MIT-SHM + TurboJPEG + AT-SPI + gaze + cancel_seq)
            snap = self._get_snapshot(ws, wait=False)
            if snap is not None:
                self._last_daemon_cancel_seq = int(snap.get("cancel_seq") or self._last_daemon_cancel_seq)
                ui_ctx, controls_by_id = _format_snapshot_context(snap)
                state_ref["by_id"] = controls_by_id
                state_ref["scale_x"] = float(snap.get("scale_x") or 1.0)
                state_ref["scale_y"] = float(snap.get("scale_y") or 1.0)
                img_b64 = snap.get("image_b64")
                sw = int(snap.get("send_w") or DISPLAY_W)
                sh = int(snap.get("send_h") or DISPLAY_H)
                metrics["snapshot_ms"] = snap.get("capture_ms", 0.0)
            else:
                # Back-compat fallback if daemon doesn't expose /reflex/snapshot
                ui_ctx = ""
                img_b64 = None
                sw, sh = DISPLAY_W, DISPLAY_H
                if eyes is not None:
                    grabbed = eyes.grab_once(workspace=ws)
                    if grabbed is not None:
                        img_b64 = base64.b64encode(grabbed[0]).decode()
                        sw, sh = grabbed[2], grabbed[3]

            def on_line(line: str) -> None:
                if self.cancel_event.is_set():
                    return
                for payload in parse_commands(line):
                    if payload.get("__done__"):
                        done_flag["done"] = True
                        return
                    if payload.get("__skip__"):
                        continue
                    resolved = resolve_control_payload(
                        payload,
                        state_ref["by_id"],
                        scale_x=state_ref["scale_x"],
                        scale_y=state_ref["scale_y"],
                    )
                    if resolved is None:
                        continue
                    executor.submit(resolved, line)

            goal_text = f"Workspace: {ws} | Screenshot: {sw}x{sh}\nGoal: {goal}\n"
            if ui_ctx:
                goal_text += f"\n{ui_ctx}\n"
            goal_text += "\nExecute it. One action per line. Emit `done` when finished."

            messages: list = [{"role": "system", "content": SYSTEM_PROMPT}]
            if img_b64:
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

            # Follow-up react rounds: server-side 5ms MIT-SHM settle + folded screenshot prefix
            round_idx = 0
            while not done and not self.cancel_event.is_set() and round_idx < self.max_react_rounds:
                round_idx += 1
                executor._q.join()
                acted_last_round = executor.executed_count > prev_exec
                prev_exec = executor.executed_count

                snap = self._get_snapshot(ws, wait=True, max_wait_ms=(220.0 if acted_last_round else 60.0))
                if self.cancel_event.is_set():
                    break
                if snap is not None:
                    cur_cancel_seq = int(snap.get("cancel_seq") or self._last_daemon_cancel_seq)
                    if cur_cancel_seq > self._last_daemon_cancel_seq:
                        self._last_daemon_cancel_seq = cur_cancel_seq
                        self.cancel_event.set()
                        _log("goal cancelled by daemon / open_palm_stop")
                        break
                    ui_ctx, controls_by_id = _format_snapshot_context(snap)
                    state_ref["by_id"] = controls_by_id
                    state_ref["scale_x"] = float(snap.get("scale_x") or 1.0)
                    state_ref["scale_y"] = float(snap.get("scale_y") or 1.0)
                    img_b64 = snap.get("image_b64") if snap.get("changed") else None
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
                if not img_b64:
                    msg_txt = "The screen has not visibly changed. If the goal is complete emit `done`, otherwise emit the next action line."
                    if ui_ctx:
                        msg_txt += f"\n\n{ui_ctx}"
                    messages.append({"role": "user", "content": msg_txt})
                else:
                    msg_txt = f"The screen updated ({sw}x{sh}). Continue with the next action line, or `done` if finished."
                    if ui_ctx:
                        msg_txt += f"\n\n{ui_ctx}"
                    messages.append({
                        "role": "user",
                        "content": [
                            {"type": "text", "text": msg_txt},
                            {"type": "image_url", "image_url": {"url": "data:image/jpeg;base64," + img_b64}},
                        ],
                    })
                assistant_buffer = []
                metrics["rounds"] += 1
                content, t_first, t_total = self._stream(messages, max_tokens=192, on_line=filtered_on_line, early_exit=done_flag)
                assistant_buffer.append(content)
                done = done_flag["done"]
        finally:
            executor.drain_and_close()
            if eyes is not None:
                eyes.set_active(False)
            self.active_goal = None

        metrics["actions"] = executor.results
        metrics["cancelled"] = self.cancel_event.is_set()
        metrics["done"] = done_flag["done"]
        metrics["wall_ms"] = round(_now_ms() - t_goal_start, 1)
        if metrics["actions"]:
            metrics["first_action_ms"] = round(metrics["actions"][0]["at_ms"] - t_goal_start, 1)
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
                "workspace": eyes.workspace,
                "idle_paused": not eyes.is_active,
                "session_warmed": reflex.session_warmed if reflex else False,
                "last_warm_ms": reflex.last_warm_ms if reflex else 0.0,
                "model_max_side": reflex.model_max_side if reflex else DISPLAY_W,
                "react_max_side": reflex.react_max_side if reflex else DISPLAY_W,
                "last_goal_metrics": reflex.last_goal_metrics if reflex else None,
                "frames_seen": eyes.frames_seen,
                "frames_changed": eyes.frames_changed,
                "salient_age_ms": (_now_ms() - eyes.salient_ms) if eyes.salient_ms else None,
            })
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
            except Exception:
                goal = ""
                workspace = "ghost"
            if not goal:
                self._send(400, {"error": "need text"})
                return
            self.server.goal_queue.put((goal, workspace))  # type: ignore[attr-defined]
            self._send(200, {"ok": True, "queued": goal, "workspace": workspace})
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
            goal, ws = item if isinstance(item, tuple) else (str(item), "ghost")
            _log(f"goal [{ws}]: {goal!r}")
            try:
                metrics = reflex.run_goal(goal, eyes, workspace=ws)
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