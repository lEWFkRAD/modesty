#!/usr/bin/env python3
"""Unified Ghosthand Reflex Daemon (`ghosthand.service`).

Collapses the entire local CUA stack into ONE single zero-copy GPU + X11 process:
  - Isolated Virtual Desktop: Xvfb :99 (1920x1080) + Openbox + live MJPEG viewer (:8767)
  - Direct Perception: Zero-copy MIT-SHM framebuffer (~1 ms) + SIMD libturbojpeg (~3.5 ms)
    + Direct libX11 Window Index (~0.2 ms) + Direct C libatspi2 (~0.1 ms)
  - Zero-JPEG Vision Grounding: MIT-SHM BGRX -> CUDA:0 RGB CHW direct DMA (~0.3 ms)
    -> GPU CUDA NCC template cache (~0.4 ms, 0 VLM calls)
    -> In-process Dexter-1-0.8B with per-shape BIT-EXACT CUDA Graph (~30 ms, 1 call)
  - Sub-Millisecond Motor Control: Direct C libatspi2 `do_action(0)` (~0.1 ms)
    + Direct C libXtst mouse & keyboard (`XTestFakeKeyEvent`: 30 chars in ~0.4 ms!)
  - Native Streamable HTTP MCP at `POST http://127.0.0.1:8767/mcp` (ZERO stdio subprocesses!)
    exposing 3 unified tools: `cua_status`, `cua_observe`, `cua_do`.
"""
from __future__ import annotations

import argparse
import base64
import contextlib
import ctypes
import gc
import getpass
import hmac
import http.server
import io
import json
import math
import os
import re
import secrets
import shlex
import shutil
import signal
import socket
import socketserver
import subprocess
import sys
import threading
import time
import urllib.parse
import uuid
from collections import OrderedDict
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Callable, Iterator

import numpy as np
import torch
import torch.nn.functional as F
from PIL import Image

_SCRIPTS_DIR = os.path.dirname(os.path.abspath(__file__))
if _SCRIPTS_DIR not in sys.path:
    sys.path.insert(0, _SCRIPTS_DIR)

from ghosthand_common import (
    DEFAULT_TOKEN_PATH,
    default_token_path as _default_token_path,
    load_ghosthand_token as load_ghosthand_auth_token,
)
from ghosthand_desktop import GnomeWindows, UinputDesktopInput, screen_offset, wait_checked
from ghosthand_guards import (
    ActionScope,
    BoundedIdempotencyStore,
    InputStopped,
    ObservationStateStore,
    canonical_request_hash,
)
from ghosthand_math import (
    FastX11WindowIndex,
    ShmDisplayCapture,
    TurboJpegEncoder,
    build_ui_salience_digest,
    fast_visual_diff,
    wait_until_settled,
)
from ghosthand_vision_utils import (
    JPEG_QUALITY,
    MODEL_IMAGE_MAX_SIDE,
    WaylandShmDesktopCapture,
    compute_delta_roi,
    compute_foveated_roi,
    downscale_bgr_for_model as _downscale_bgr_for_model,
    draw_gaze_reticle_bgr,
    encode_model_jpeg as _encode_model_jpeg_impl,
)

DEFAULT_HOST = "127.0.0.1"
DEFAULT_PORT = 8767
DEFAULT_GHOST_DISPLAY = ":99"
DEFAULT_WIDTH = 1920
DEFAULT_HEIGHT = 1080
PROTOCOL_VERSION = "2024-11-05"
SERVER_VERSION = "2.1.0-unified-fastvoice"

MAX_REQUEST_BODY_BYTES = 2 * 1024 * 1024
# Strict allowlist for the legacy /launch endpoint (disabled by default). The
# endpoint never runs a shell; command must be a single allowlisted executable.
LAUNCH_ALLOWED_EXECUTABLES = frozenset({
    "xterm",
    "alacritty",
    "gnome-terminal",
    "firefox",
    "chromium",
    "chromium-browser",
    "google-chrome",
    "nautilus",
    "thunar",
    "gedit",
    "mousepad",
    "galculator",
    "gnome-calculator",
    "libreoffice",
    "soffice",
})
_LAUNCH_FORBIDDEN_ARGS = frozenset({"-e", "--", "-x", "-c", "--command", "-exec"})

_TURBOJPEG = TurboJpegEncoder()


def load_or_create_auth_token(
    env: Any = None,
    token_path: str | os.PathLike[str] | None = None,
) -> str:
    """Load the bearer token, or generate one into a 0600 file."""
    existing = load_ghosthand_auth_token(env=env, token_path=token_path)
    if existing:
        return existing
    env = os.environ if env is None else env
    path = Path(token_path) if token_path is not None else _default_token_path(env)
    path.parent.mkdir(parents=True, exist_ok=True)
    try:
        os.chmod(path.parent, 0o700)
    except OSError:
        pass
    token = secrets.token_urlsafe(32)
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            fh.write(token + "\n")
    finally:
        try:
            os.chmod(path, 0o600)
        except OSError:
            pass
    return token


def _bearer_token(auth_header: str | None) -> str | None:
    if not auth_header:
        return None
    parts = auth_header.strip().split(None, 1)
    if len(parts) != 2 or parts[0].lower() != "bearer":
        return None
    token = parts[1].strip()
    return token or None


def check_bearer_auth(headers: Any, expected_token: str | None) -> bool:
    """Constant-time bearer-token check; fail closed on missing/empty token."""
    if not expected_token:
        return False
    provided = _bearer_token(headers.get("Authorization"))
    if not provided:
        return False
    return hmac.compare_digest(provided, expected_token)


def allowed_cors_origin(origin: str | None) -> str | None:
    """Return the origin if it is a loopback Modesty origin, else None."""
    if not origin:
        return None
    origin = origin.strip()
    if origin == "modesty://localhost":
        return origin
    try:
        parsed = urllib.parse.urlsplit(origin)
    except ValueError:
        return None
    if parsed.scheme != "http" or parsed.path not in ("", "/") or parsed.query or parsed.fragment:
        return None
    host = (parsed.hostname or "").lower()
    if host not in ("127.0.0.1", "localhost", "::1"):
        return None
    return origin


def validate_launch_target(command: str, args: Any = None) -> str:
    """Validate a /launch request; returns the executable or raises.

    Raises PermissionError for non-allowlisted executables/command-execution
    flags, ValueError for malformed input, FileNotFoundError if unresolvable.
    """
    cmd_text = str(command or "").strip()
    if not cmd_text:
        raise ValueError("command must be non-empty")
    if any(ch in cmd_text for ch in ("\x00", "\n", "\r")):
        raise ValueError("command contains control characters")
    if args is not None and not isinstance(args, list):
        raise ValueError("args must be a JSON array")
    if args is None:
        try:
            parts = shlex.split(cmd_text)
        except ValueError as err:
            raise ValueError(f"invalid command: {err}") from err
        if len(parts) != 1:
            raise PermissionError(
                "launch accepts a single allowlisted executable; pass args separately"
            )
        exe_candidate = parts[0]
    else:
        if any(ch.isspace() for ch in cmd_text):
            raise PermissionError("launch command must be a single executable path")
        exe_candidate = cmd_text
        for raw_arg in args:
            arg = str(raw_arg)
            if any(ch in arg for ch in ("\x00", "\n", "\r")):
                raise ValueError("launch args contain control characters")
            if arg in _LAUNCH_FORBIDDEN_ARGS or arg.startswith("--execute="):
                raise PermissionError("launch args may not request command execution")
    base = os.path.basename(exe_candidate)
    if base not in LAUNCH_ALLOWED_EXECUTABLES:
        raise PermissionError(f"executable is not allowlisted: {base or exe_candidate!r}")
    if os.path.isabs(exe_candidate):
        if not (os.path.isfile(exe_candidate) and os.access(exe_candidate, os.X_OK)):
            raise FileNotFoundError(f"executable not found or not executable: {exe_candidate}")
        resolved = exe_candidate
    else:
        resolved = shutil.which(exe_candidate)
        if not resolved:
            raise FileNotFoundError(f"executable not found: {exe_candidate}")
    return resolved


def _encode_model_jpeg(bgr: np.ndarray, *, max_side: int = MODEL_IMAGE_MAX_SIDE, quality: int = JPEG_QUALITY) -> bytes | None:
    return _encode_model_jpeg_impl(bgr, turbojpeg=_TURBOJPEG, max_side=max_side, quality=quality)


_XERR_CB_TYPE = ctypes.CFUNCTYPE(ctypes.c_int, ctypes.c_void_p, ctypes.c_void_p)
_XERR_NOOP = _XERR_CB_TYPE(lambda _d, _e: 0)


# ---------------------------------------------------------------------------
# 1. Direct C libXtst Mouse & Keyboard Driver (~0.4 ms for 30-char typing!)
# ---------------------------------------------------------------------------

_SHIFTED_KEYSYMS: dict[str, str] = {
    "!": "exclam", "@": "at", "#": "numbersign", "$": "dollar", "%": "percent",
    "^": "asciicircum", "&": "ampersand", "*": "asterisk", "(": "parenleft",
    ")": "parenright", "_": "underscore", "+": "plus", "{": "braceleft",
    "}": "braceright", "|": "bar", ":": "colon", '"': "quotedbl", "<": "less",
    ">": "greater", "?": "question", "~": "asciitilde",
}

_PLAIN_KEYSYMS: dict[str, str] = {
    " ": "space", "-": "minus", "=": "equal", "[": "bracketleft", "]": "bracketright",
    "\\": "backslash", ";": "semicolon", "'": "apostrophe", ",": "comma",
    ".": "period", "/": "slash", "`": "grave", "\n": "Return", "\t": "Tab",
}

_KEY_ALIASES: dict[str, str] = {
    "enter": "Return", "return": "Return", "ret": "Return",
    "esc": "Escape", "escape": "Escape",
    "tab": "Tab", "space": "space",
    "backspace": "BackSpace", "bs": "BackSpace", "delete": "Delete", "del": "Delete",
    "up": "Up", "down": "Down", "left": "Left", "right": "Right",
    "home": "Home", "end": "End", "pageup": "Page_Up", "pagedown": "Page_Down",
    "ctrl": "Control_L", "control": "Control_L", "alt": "Alt_L",
    "shift": "Shift_L", "super": "Super_L", "meta": "Super_L", "win": "Super_L",
}


class DirectXTestInput:
    """Zero-subprocess direct libX11 + libXtst mouse & keyboard driver."""

    delivery = "direct_xtest"

    def __init__(self, display: str | None = None) -> None:
        self.display_name = display
        self._lock = threading.Lock()
        self._x11 = ctypes.CDLL("libX11.so.6")
        self._xtst = ctypes.CDLL("libXtst.so.6")

        self._x11.XSetErrorHandler.argtypes = [_XERR_CB_TYPE]
        self._x11.XSetErrorHandler.restype = ctypes.c_void_p
        self._x11.XSetErrorHandler(_XERR_NOOP)

        self._x11.XOpenDisplay.argtypes = [ctypes.c_char_p]
        self._x11.XOpenDisplay.restype = ctypes.c_void_p
        self._x11.XCloseDisplay.argtypes = [ctypes.c_void_p]
        self._x11.XFlush.argtypes = [ctypes.c_void_p]
        self._x11.XSync.argtypes = [ctypes.c_void_p, ctypes.c_int]
        self._x11.XDefaultRootWindow.argtypes = [ctypes.c_void_p]
        self._x11.XDefaultRootWindow.restype = ctypes.c_ulong
        self._x11.XQueryPointer.argtypes = [
            ctypes.c_void_p, ctypes.c_ulong,
            ctypes.POINTER(ctypes.c_ulong), ctypes.POINTER(ctypes.c_ulong),
            ctypes.POINTER(ctypes.c_int), ctypes.POINTER(ctypes.c_int),
            ctypes.POINTER(ctypes.c_int), ctypes.POINTER(ctypes.c_int),
            ctypes.POINTER(ctypes.c_uint),
        ]
        self._x11.XQueryPointer.restype = ctypes.c_int
        self._x11.XStringToKeysym.argtypes = [ctypes.c_char_p]
        self._x11.XStringToKeysym.restype = ctypes.c_ulong
        self._x11.XKeysymToKeycode.argtypes = [ctypes.c_void_p, ctypes.c_ulong]
        self._x11.XKeysymToKeycode.restype = ctypes.c_uint
        self._x11.XRaiseWindow.argtypes = [ctypes.c_void_p, ctypes.c_ulong]
        self._x11.XSetInputFocus.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_int, ctypes.c_ulong]

        self._xtst.XTestFakeMotionEvent.argtypes = [ctypes.c_void_p, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_ulong]
        self._xtst.XTestFakeButtonEvent.argtypes = [ctypes.c_void_p, ctypes.c_uint, ctypes.c_int, ctypes.c_ulong]
        self._xtst.XTestFakeKeyEvent.argtypes = [ctypes.c_void_p, ctypes.c_uint, ctypes.c_int, ctypes.c_ulong]

        self._dpy: int | None = None
        self._root: int = 0
        self._shift_kc: int = 0

    def _ensure(self) -> tuple[int, int]:
        if self._dpy:
            return self._dpy, self._root
        dpy = self._x11.XOpenDisplay(self.display_name.encode() if self.display_name else None)
        if not dpy:
            raise RuntimeError(f"XOpenDisplay({self.display_name!r}) failed")
        self._dpy = dpy
        self._root = self._x11.XDefaultRootWindow(dpy)
        self._shift_kc = int(self._x11.XKeysymToKeycode(dpy, self._x11.XStringToKeysym(b"Shift_L")))
        return self._dpy, self._root

    def cursor_pos(self) -> tuple[int, int]:
        with self._lock:
            dpy, root = self._ensure()
            rr, cr = ctypes.c_ulong(), ctypes.c_ulong()
            rx, ry, wx, wy = ctypes.c_int(), ctypes.c_int(), ctypes.c_int(), ctypes.c_int()
            mask = ctypes.c_uint()
            self._x11.XQueryPointer(
                dpy, root, ctypes.byref(rr), ctypes.byref(cr),
                ctypes.byref(rx), ctypes.byref(ry), ctypes.byref(wx), ctypes.byref(wy), ctypes.byref(mask),
            )
            return int(rx.value), int(ry.value)

    def focus_window(self, window_id: int) -> float:
        with self._lock:
            dpy, _ = self._ensure()
            t0 = time.perf_counter()
            self._x11.XRaiseWindow(dpy, int(window_id))
            self._x11.XSetInputFocus(dpy, int(window_id), 1, 0)  # RevertToPointerRoot, CurrentTime
            self._x11.XSync(dpy, 0)
            return (time.perf_counter() - t0) * 1000.0

    def click(self, x: int, y: int, button: str = "left", count: int = 1) -> float:
        btn = 3 if button == "right" else (2 if button == "middle" else 1)
        with self._lock:
            dpy, _ = self._ensure()
            t0 = time.perf_counter()
            self._xtst.XTestFakeMotionEvent(dpy, -1, int(x), int(y), 0)
            for i in range(max(1, min(int(count), 3))):
                self._xtst.XTestFakeButtonEvent(dpy, btn, 1, 0)
                self._xtst.XTestFakeButtonEvent(dpy, btn, 0, 0)
                if i + 1 < count:
                    self._x11.XFlush(dpy)
                    time.sleep(0.03)
            self._x11.XSync(dpy, 0)
            return (time.perf_counter() - t0) * 1000.0

    def drag(
        self, x1: int, y1: int, x2: int, y2: int, steps: int = 12, check: Callable[[], None] | None = None
    ) -> float:
        with self._lock:
            dpy, _ = self._ensure()
            t0 = time.perf_counter()
            self._xtst.XTestFakeMotionEvent(dpy, -1, int(x1), int(y1), 0)
            self._xtst.XTestFakeButtonEvent(dpy, 1, 1, 0)
            self._x11.XFlush(dpy)
            try:
                for i in range(1, max(2, steps) + 1):
                    if check is not None:
                        check()
                    f = i / float(max(2, steps))
                    mx = int(round(x1 + (x2 - x1) * f))
                    my = int(round(y1 + (y2 - y1) * f))
                    self._xtst.XTestFakeMotionEvent(dpy, -1, mx, my, 0)
                    self._x11.XFlush(dpy)
                    time.sleep(0.004)
            finally:
                self._xtst.XTestFakeButtonEvent(dpy, 1, 0, 0)
                self._x11.XSync(dpy, 0)
            return (time.perf_counter() - t0) * 1000.0

    def scroll(self, x: int, y: int, ticks: int, check: Callable[[], None] | None = None) -> float:
        btn = 4 if ticks > 0 else 5
        with self._lock:
            dpy, _ = self._ensure()
            t0 = time.perf_counter()
            self._xtst.XTestFakeMotionEvent(dpy, -1, int(x), int(y), 0)
            for _ in range(min(abs(int(ticks)), 30)):
                if check is not None:
                    check()
                self._xtst.XTestFakeButtonEvent(dpy, btn, 1, 0)
                self._xtst.XTestFakeButtonEvent(dpy, btn, 0, 0)
            self._x11.XSync(dpy, 0)
            return (time.perf_counter() - t0) * 1000.0

    def move(self, x: int, y: int) -> float:
        """Move the pointer without clicking (hover / positioning)."""
        with self._lock:
            dpy, _ = self._ensure()
            t0 = time.perf_counter()
            self._xtst.XTestFakeMotionEvent(dpy, -1, int(x), int(y), 0)
            self._x11.XFlush(dpy)
            return (time.perf_counter() - t0) * 1000.0

    def hold(
        self, x: int, y: int, button: str = "left", ms: int = 500, check: Callable[[], None] | None = None
    ) -> float:
        """Press and hold a mouse button at (x, y) for ms milliseconds, then release."""
        btn = 3 if button == "right" else (2 if button == "middle" else 1)
        dur = max(0.05, min(int(ms), 5000) / 1000.0)
        with self._lock:
            dpy, _ = self._ensure()
            t0 = time.perf_counter()
            self._xtst.XTestFakeMotionEvent(dpy, -1, int(x), int(y), 0)
            self._x11.XFlush(dpy)
            self._xtst.XTestFakeButtonEvent(dpy, btn, 1, 0)
            self._x11.XFlush(dpy)
            try:
                wait_checked(dur, check)
            finally:
                self._xtst.XTestFakeButtonEvent(dpy, btn, 0, 0)
                self._x11.XSync(dpy, 0)
            return (time.perf_counter() - t0) * 1000.0

    def _resolve_keysym(self, dpy: int, key: str) -> tuple[int, bool]:
        if len(key) == 1:
            if "A" <= key <= "Z":
                ks = self._x11.XStringToKeysym(key.lower().encode())
                return int(self._x11.XKeysymToKeycode(dpy, ks)), True
            if key in _SHIFTED_KEYSYMS:
                ks = self._x11.XStringToKeysym(_SHIFTED_KEYSYMS[key].encode())
                return int(self._x11.XKeysymToKeycode(dpy, ks)), True
            sym_name = _PLAIN_KEYSYMS.get(key, key)
            ks = self._x11.XStringToKeysym(sym_name.encode())
            return int(self._x11.XKeysymToKeycode(dpy, ks)), False
        mapped = _KEY_ALIASES.get(key.strip().lower(), key.strip())
        ks = self._x11.XStringToKeysym(mapped.encode())
        return int(self._x11.XKeysymToKeycode(dpy, ks)), False

    def type_text(self, text: str, check: Callable[[str], None] | None = None) -> float:
        with self._lock:
            dpy, _ = self._ensure()
            t0 = time.perf_counter()
            for ch in text:
                if check is not None:
                    check(ch)
                kc, need_shift = self._resolve_keysym(dpy, ch)
                if not kc:
                    continue
                if need_shift and self._shift_kc:
                    self._xtst.XTestFakeKeyEvent(dpy, self._shift_kc, 1, 0)
                self._xtst.XTestFakeKeyEvent(dpy, kc, 1, 0)
                self._xtst.XTestFakeKeyEvent(dpy, kc, 0, 0)
                if need_shift and self._shift_kc:
                    self._xtst.XTestFakeKeyEvent(dpy, self._shift_kc, 0, 0)
            self._x11.XSync(dpy, 0)
            return (time.perf_counter() - t0) * 1000.0

    def press_key(self, key: str, modifiers: list[str] | None = None) -> float:
        with self._lock:
            dpy, _ = self._ensure()
            t0 = time.perf_counter()
            mod_kcs: list[int] = []
            for m in modifiers or []:
                mkc, _ = self._resolve_keysym(dpy, m)
                if mkc:
                    self._xtst.XTestFakeKeyEvent(dpy, mkc, 1, 0)
                    mod_kcs.append(mkc)
            kc, need_shift = self._resolve_keysym(dpy, key)
            if need_shift and self._shift_kc and self._shift_kc not in mod_kcs:
                self._xtst.XTestFakeKeyEvent(dpy, self._shift_kc, 1, 0)
            if kc:
                self._xtst.XTestFakeKeyEvent(dpy, kc, 1, 0)
                self._xtst.XTestFakeKeyEvent(dpy, kc, 0, 0)
            if need_shift and self._shift_kc and self._shift_kc not in mod_kcs:
                self._xtst.XTestFakeKeyEvent(dpy, self._shift_kc, 0, 0)
            for mkc in reversed(mod_kcs):
                self._xtst.XTestFakeKeyEvent(dpy, mkc, 0, 0)
            self._x11.XSync(dpy, 0)
            return (time.perf_counter() - t0) * 1000.0

    def hotkey(self, keys: list[str]) -> float:
        if not keys:
            return 0.0
        if len(keys) == 1:
            return self.press_key(keys[0])
        return self.press_key(keys[-1], modifiers=keys[:-1])

    def close(self) -> None:
        with self._lock:
            if self._dpy:
                try:
                    self._x11.XCloseDisplay(self._dpy)
                except Exception:
                    pass
                self._dpy = None


# ---------------------------------------------------------------------------
# 2. Pure-C Direct libatspi.so.0 Accessibility Engine (~0.1 ms click!)
# ---------------------------------------------------------------------------

class _AtspiRect(ctypes.Structure):
    _fields_ = [("x", ctypes.c_int), ("y", ctypes.c_int), ("width", ctypes.c_int), ("height", ctypes.c_int)]


_ACTIONABLE_ROLES = {
    "button", "push button", "pushbutton", "toggle button", "togglebutton",
    "check box", "checkbox", "radio button", "menu item", "menuitem",
    "page tab", "tab", "link", "text", "entry", "combo box", "spin button",
    "list item", "tree item", "menu button",
}

_LABEL_SYNONYMS: dict[str, tuple[str, ...]] = {
    "*": ("×", "multiply"), "x": ("×", "multiply"), "×": ("*", "multiply"),
    "/": ("÷", "divide"), "÷": ("/", "divide"),
    "-": ("−", "subtract", "minus"), "−": ("-", "subtract", "minus"),
    "+": ("+", "add", "plus"), "=": ("=", "equals", "calculate"),
}


def _extract_candidates(instruction: str, target_text: str | None = None) -> list[str]:
    out: list[str] = []
    if target_text and target_text.strip():
        out.append(target_text.strip())
    for m in re.finditer(r"['\"]([^'\"]{1,60})['\"]", instruction):
        s = m.group(1).strip()
        if s and s not in out:
            out.append(s)
    m = re.search(
        r"\b(?:click|press|tap|select|toggle|open|hit)\s+(?:on\s+)?(?:the\s+)?([^\.,;]{1,48}?)(?:\s+(?:button|tab|menu|icon|link|item|key|on\s+the|in\s+the)|$)",
        instruction,
        re.IGNORECASE,
    )
    if m:
        cand = m.group(1).strip()
        if cand and cand not in out:
            out.append(cand)
    expanded: list[str] = []
    for c in out:
        if c not in expanded:
            expanded.append(c)
        for syn in _LABEL_SYNONYMS.get(c.lower(), ()):
            if syn not in expanded:
                expanded.append(syn)
    return expanded


def _score_ax_el(el: dict[str, Any], candidates: list[str]) -> int:
    if not el.get("enabled", True):
        return 0
    label = str(el.get("label") or "").strip().lower()
    role = str(el.get("role") or "").strip().lower()
    if not label:
        return 0
    best = 0
    for c in candidates:
        cl = c.strip().lower()
        if not cl:
            continue
        sc = 0
        if label == cl:
            sc = 100
        elif len(cl) >= 2 and label.startswith(cl):
            sc = 82
        elif len(cl) >= 2 and cl in label:
            sc = 72
        elif len(label) >= 3 and label in cl:
            sc = 62
        if sc > 0 and role in _ACTIONABLE_ROLES:
            sc += 10
        best = max(best, sc)
    return best


class DirectCAtspiEngine:
    """Pure ctypes libatspi.so.0 engine — works in any Python version with zero PyGObject."""

    def __init__(self, cache_ttl_s: float = 2.0) -> None:
        self.cache_ttl_s = cache_ttl_s
        self._lock = threading.Lock()
        self.available = False
        self._cache: dict[int, tuple[float, str, list[dict[str, Any]]]] = {}
        self.window_frame: dict[int, dict[str, int] | None] = {}  # pid -> the walked window, as the app reports it
        try:
            self._atspi = ctypes.CDLL("libatspi.so.0")
            self._gobj = ctypes.CDLL("libgobject-2.0.so.0")
            self._glib = ctypes.CDLL("libglib-2.0.so.0")
            self._atspi.atspi_init.restype = ctypes.c_int
            self._atspi.atspi_get_desktop.argtypes = [ctypes.c_int]
            self._atspi.atspi_get_desktop.restype = ctypes.c_void_p
            self._atspi.atspi_accessible_get_child_count.argtypes = [ctypes.c_void_p, ctypes.POINTER(ctypes.c_void_p)]
            self._atspi.atspi_accessible_get_child_count.restype = ctypes.c_int
            self._atspi.atspi_accessible_get_child_at_index.argtypes = [ctypes.c_void_p, ctypes.c_int, ctypes.POINTER(ctypes.c_void_p)]
            self._atspi.atspi_accessible_get_child_at_index.restype = ctypes.c_void_p
            self._atspi.atspi_accessible_get_name.argtypes = [ctypes.c_void_p, ctypes.POINTER(ctypes.c_void_p)]
            self._atspi.atspi_accessible_get_name.restype = ctypes.c_void_p
            self._atspi.atspi_accessible_get_role_name.argtypes = [ctypes.c_void_p, ctypes.POINTER(ctypes.c_void_p)]
            self._atspi.atspi_accessible_get_role_name.restype = ctypes.c_void_p
            self._atspi.atspi_accessible_get_process_id.argtypes = [ctypes.c_void_p, ctypes.POINTER(ctypes.c_void_p)]
            self._atspi.atspi_accessible_get_process_id.restype = ctypes.c_uint
            self._atspi.atspi_accessible_get_action_iface.argtypes = [ctypes.c_void_p]
            self._atspi.atspi_accessible_get_action_iface.restype = ctypes.c_void_p
            self._atspi.atspi_action_get_n_actions.argtypes = [ctypes.c_void_p, ctypes.POINTER(ctypes.c_void_p)]
            self._atspi.atspi_action_get_n_actions.restype = ctypes.c_int
            self._atspi.atspi_action_do_action.argtypes = [ctypes.c_void_p, ctypes.c_int, ctypes.POINTER(ctypes.c_void_p)]
            self._atspi.atspi_action_do_action.restype = ctypes.c_int
            self._atspi.atspi_accessible_get_component_iface.argtypes = [ctypes.c_void_p]
            self._atspi.atspi_accessible_get_component_iface.restype = ctypes.c_void_p
            self._atspi.atspi_component_get_extents.argtypes = [ctypes.c_void_p, ctypes.c_int, ctypes.POINTER(ctypes.c_void_p)]
            self._atspi.atspi_component_get_extents.restype = ctypes.POINTER(_AtspiRect)
            self._atspi.atspi_accessible_get_text_iface.argtypes = [ctypes.c_void_p]
            self._atspi.atspi_accessible_get_text_iface.restype = ctypes.c_void_p
            self._atspi.atspi_text_get_character_count.argtypes = [ctypes.c_void_p, ctypes.POINTER(ctypes.c_void_p)]
            self._atspi.atspi_text_get_character_count.restype = ctypes.c_int
            self._atspi.atspi_text_get_text.argtypes = [ctypes.c_void_p, ctypes.c_int, ctypes.c_int, ctypes.POINTER(ctypes.c_void_p)]
            self._atspi.atspi_text_get_text.restype = ctypes.c_void_p
            self._atspi.atspi_accessible_get_state_set.argtypes = [ctypes.c_void_p]
            self._atspi.atspi_accessible_get_state_set.restype = ctypes.c_void_p
            self._atspi.atspi_state_set_contains.argtypes = [ctypes.c_void_p, ctypes.c_int]
            self._atspi.atspi_state_set_contains.restype = ctypes.c_int
            self._atspi.atspi_accessible_clear_cache_single.argtypes = [ctypes.c_void_p]
            self._gobj.g_object_unref.argtypes = [ctypes.c_void_p]
            self._glib.g_free.argtypes = [ctypes.c_void_p]
            self._atspi.atspi_init()
            self.available = True
        except Exception:
            self.available = False

    def _cstr(self, ptr: int | None) -> str:
        if not ptr:
            return ""
        try:
            return ctypes.string_at(ptr).decode("utf-8", errors="replace")
        finally:
            self._glib.g_free(ptr)

    def _is_active(self, window: int) -> bool | None:
        self._atspi.atspi_accessible_clear_cache_single(window)
        states = self._atspi.atspi_accessible_get_state_set(window)
        if not states:
            return None
        try:
            return bool(self._atspi.atspi_state_set_contains(states, 1))  # ATSPI_STATE_ACTIVE
        finally:
            self._gobj.g_object_unref(states)

    def window_active(self, pid: int) -> bool | None:
        """Does this app believe one of its windows is getting input? None if the app can't be asked."""
        if not self.available:
            return None
        a, unref = self._atspi, self._gobj.g_object_unref

        def child(acc: int, i: int) -> int | None:
            return a.atspi_accessible_get_child_at_index(acc, i, ctypes.byref(ctypes.c_void_p()))

        with self._lock:
            desk = a.atspi_get_desktop(0)
            if not desk:
                return None
            try:
                a.atspi_accessible_clear_cache_single(desk)
                for i in range(max(0, a.atspi_accessible_get_child_count(desk, ctypes.byref(ctypes.c_void_p())))):
                    app = child(desk, i)
                    if not app:
                        continue
                    try:
                        if int(a.atspi_accessible_get_process_id(app, ctypes.byref(ctypes.c_void_p()))) != int(pid):
                            continue
                        a.atspi_accessible_clear_cache_single(app)
                        known = False
                        for k in range(max(0, a.atspi_accessible_get_child_count(app, ctypes.byref(ctypes.c_void_p())))):
                            top = child(app, k)
                            if not top:
                                continue
                            try:
                                active = self._is_active(top)
                                if active:
                                    return True
                                known = known or active is not None
                            finally:
                                unref(top)
                        return False if known else None
                    finally:
                        unref(app)
            finally:
                unref(desk)
        return None

    def _release_nodes(self, nodes: list[dict[str, Any]]) -> None:
        for n in nodes:
            p = n.get("_act_ptr")
            if p:
                try:
                    self._gobj.g_object_unref(p)
                except Exception:
                    pass
                n["_act_ptr"] = None

    def _walk_pid_locked(self, pid: int, max_nodes: int = 240, max_depth: int = 12) -> tuple[str, list[dict[str, Any]]]:
        err = ctypes.c_void_p()
        desk = self._atspi.atspi_get_desktop(0)
        if not desk:
            return "", []
        target_app = None
        try:
            cnt = self._atspi.atspi_accessible_get_child_count(desk, ctypes.byref(err))
            for i in range(max(0, cnt)):
                err = ctypes.c_void_p()
                app = self._atspi.atspi_accessible_get_child_at_index(desk, i, ctypes.byref(err))
                if not app:
                    continue
                err = ctypes.c_void_p()
                apid = int(self._atspi.atspi_accessible_get_process_id(app, ctypes.byref(err)))
                if apid == int(pid):
                    target_app = app
                    break
                self._gobj.g_object_unref(app)
        finally:
            self._gobj.g_object_unref(desk)

        if not target_app:
            return "", []

        nodes: list[dict[str, Any]] = []
        win_title = ""
        try:
            err = ctypes.c_void_p()
            wcnt = self._atspi.atspi_accessible_get_child_count(target_app, ctypes.byref(err))
            if wcnt <= 0:
                return "", []
            # The active window if the app names one, else the last child (topmost window / modal dialog)
            top = None
            for k in range(wcnt - 1, -1, -1):
                err = ctypes.c_void_p()
                cand = self._atspi.atspi_accessible_get_child_at_index(target_app, k, ctypes.byref(err))
                if not cand:
                    continue
                if wcnt > 1 and self._is_active(cand):
                    if top:
                        self._gobj.g_object_unref(top)
                    top = cand
                    break
                if top is None:
                    top = cand
                else:
                    self._gobj.g_object_unref(cand)
            if not top:
                return "", []
            try:
                err = ctypes.c_void_p()
                win_title = self._cstr(self._atspi.atspi_accessible_get_name(top, ctypes.byref(err)))

                def dfs(acc: int, depth: int) -> None:
                    if len(nodes) >= max_nodes or depth > max_depth:
                        return
                    e = ctypes.c_void_p()
                    role = self._cstr(self._atspi.atspi_accessible_get_role_name(acc, ctypes.byref(e)))
                    e = ctypes.c_void_p()
                    label = self._cstr(self._atspi.atspi_accessible_get_name(acc, ctypes.byref(e)))
                    val = ""
                    ti = self._atspi.atspi_accessible_get_text_iface(acc)
                    if ti:
                        e = ctypes.c_void_p()
                        nch = int(self._atspi.atspi_text_get_character_count(ti, ctypes.byref(e)))
                        if nch > 0:
                            e = ctypes.c_void_p()
                            val = self._cstr(self._atspi.atspi_text_get_text(ti, 0, min(nch, 120), ctypes.byref(e)))
                        self._gobj.g_object_unref(ti)

                    act_ptr = self._atspi.atspi_accessible_get_action_iface(acc)
                    has_act = False
                    if act_ptr:
                        e = ctypes.c_void_p()
                        nact = int(self._atspi.atspi_action_get_n_actions(act_ptr, ctypes.byref(e)))
                        if nact > 0:
                            has_act = True
                        else:
                            self._gobj.g_object_unref(act_ptr)
                            act_ptr = None

                    frame = None
                    ci = self._atspi.atspi_accessible_get_component_iface(acc)
                    if ci:
                        e = ctypes.c_void_p()
                        rp = self._atspi.atspi_component_get_extents(ci, 0, ctypes.byref(e))
                        if rp:
                            r = rp.contents
                            if r.width > 0 and r.height > 0:
                                frame = {"x": int(r.x), "y": int(r.y), "w": int(r.width), "h": int(r.height)}
                            self._glib.g_free(rp)
                        self._gobj.g_object_unref(ci)
                    if depth == 0:
                        self.window_frame[int(pid)] = frame

                    if has_act or role in _ACTIONABLE_ROLES or val:
                        nodes.append({
                            "role": role,
                            "label": label,
                            "value": val,
                            "enabled": True,
                            "frame": frame,
                            "_act_ptr": act_ptr if has_act else None,
                        })
                    elif act_ptr:
                        self._gobj.g_object_unref(act_ptr)

                    e = ctypes.c_void_p()
                    cc = self._atspi.atspi_accessible_get_child_count(acc, ctypes.byref(e))
                    for k in range(max(0, cc)):
                        if len(nodes) >= max_nodes:
                            break
                        e = ctypes.c_void_p()
                        ch = self._atspi.atspi_accessible_get_child_at_index(acc, k, ctypes.byref(e))
                        if ch:
                            try:
                                dfs(ch, depth + 1)
                            finally:
                                self._gobj.g_object_unref(ch)

                dfs(top, 0)
            finally:
                self._gobj.g_object_unref(top)
        finally:
            self._gobj.g_object_unref(target_app)
        return win_title, nodes

    def get_nodes(self, pid: int, *, force_refresh: bool = False) -> tuple[str, list[dict[str, Any]], float, bool]:
        if not self.available:
            return "", [], 0.0, False
        now = time.monotonic()
        with self._lock:
            cached = self._cache.get(int(pid))
            if not force_refresh and cached is not None and (now - cached[0]) <= self.cache_ttl_s:
                return cached[1], cached[2], 0.0, True
            if cached is not None:
                self._release_nodes(cached[2])
            t0 = time.perf_counter()
            title, nodes = self._walk_pid_locked(int(pid))
            ms = (time.perf_counter() - t0) * 1000.0
            self._cache[int(pid)] = (time.monotonic(), title, nodes)
            return title, nodes, ms, False

    def click_best(self, pid: int, candidates: list[str], count: int = 1) -> dict[str, Any] | None:
        if not self.available or not candidates:
            return None
        title, nodes, walk_ms, cache_hit = self.get_nodes(pid, force_refresh=False)
        best, best_sc = None, 0
        for el in nodes:
            if not el.get("_act_ptr"):
                continue
            sc = _score_ax_el(el, candidates)
            if sc > best_sc:
                best, best_sc = el, sc
        if (best is None or best_sc < 60) and cache_hit:
            title, nodes, walk_ms, cache_hit = self.get_nodes(pid, force_refresh=True)
            best, best_sc = None, 0
            for el in nodes:
                if not el.get("_act_ptr"):
                    continue
                sc = _score_ax_el(el, candidates)
                if sc > best_sc:
                    best, best_sc = el, sc
        if best is None or best_sc < 60 or not best.get("_act_ptr"):
            return None
        # Pre-click target re-verification (audit #4): if we matched from a cached
        # tree, verify the action interface still reports >= 1 live action before
        # dispatching; if stale/gone, force-refresh once and re-match.
        verified_live = True
        if cache_hit:
            with self._lock:
                ver_err = ctypes.c_void_p()
                nact = int(self._atspi.atspi_action_get_n_actions(best["_act_ptr"], ctypes.byref(ver_err)))
                verified_live = (not ver_err.value) and nact > 0
            if not verified_live:
                title, nodes, walk_ms, cache_hit = self.get_nodes(pid, force_refresh=True)
                best, best_sc = None, 0
                for el in nodes:
                    if not el.get("_act_ptr"):
                        continue
                    sc = _score_ax_el(el, candidates)
                    if sc > best_sc:
                        best, best_sc = el, sc
                if best is None or best_sc < 60 or not best.get("_act_ptr"):
                    return None
                verified_live = True
        with self._lock:
            t0 = time.perf_counter()
            for _ in range(max(1, min(int(count), 3))):
                err = ctypes.c_void_p()
                ok = self._atspi.atspi_action_do_action(best["_act_ptr"], 0, ctypes.byref(err))
                if not ok:
                    return None
            click_ms = (time.perf_counter() - t0) * 1000.0
        frame = best.get("frame")
        cx = int(frame["x"] + frame["w"] / 2) if isinstance(frame, dict) else None
        cy = int(frame["y"] + frame["h"] / 2) if isinstance(frame, dict) else None
        pub = [{k: v for k, v in n.items() if k != "_act_ptr"} for n in nodes]
        return {
            "window_title": title,
            "cache_hit": cache_hit,
            "target_reverified": verified_live,
            "walk_ms": round(walk_ms, 3),
            "click_ms": round(click_ms, 3),
            "role": best.get("role"),
            "label": best.get("label"),
            "frame": frame,
            "click_x": cx,
            "click_y": cy,
            "elements": pub,
        }

    def find_best(self, pid: int, candidates: list[str]) -> dict[str, Any] | None:
        """Read-only AT-SPI target lookup (for Coaching / dry-run mode without clicking)."""
        if not self.available or not candidates:
            return None
        title, nodes, walk_ms, cache_hit = self.get_nodes(pid, force_refresh=False)
        best, best_sc = None, 0
        for el in nodes:
            frame = el.get("frame")
            if not isinstance(frame, dict) or frame.get("w", 0) <= 0 or frame.get("h", 0) <= 0:
                continue
            sc = _score_ax_el(el, candidates)
            if sc > best_sc:
                best, best_sc = el, sc
        if (best is None or best_sc < 60) and cache_hit:
            title, nodes, walk_ms, cache_hit = self.get_nodes(pid, force_refresh=True)
            best, best_sc = None, 0
            for el in nodes:
                frame = el.get("frame")
                if not isinstance(frame, dict) or frame.get("w", 0) <= 0 or frame.get("h", 0) <= 0:
                    continue
                sc = _score_ax_el(el, candidates)
                if sc > best_sc:
                    best, best_sc = el, sc
        if best is None or best_sc < 60:
            return None
        frame = best.get("frame")
        cx = int(frame["x"] + frame["w"] / 2)
        cy = int(frame["y"] + frame["h"] / 2)
        pub = [{k: v for k, v in n.items() if k != "_act_ptr"} for n in nodes]
        return {
            "window_title": title,
            "walk_ms": round(walk_ms, 3),
            "role": best.get("role"),
            "label": best.get("label"),
            "frame": frame,
            "click_x": cx,
            "click_y": cy,
            "elements": pub,
        }

    def click_at(self, pid: int, x: int, y: int, count: int = 1) -> dict[str, Any] | None:
        """Background AT-SPI do_action(0) on the smallest actionable element containing (x, y)."""
        if not self.available:
            return None
        title, nodes, walk_ms, cache_hit = self.get_nodes(pid, force_refresh=False)
        best = None
        best_area = 10**12
        for el in nodes:
            if not el.get("_act_ptr"):
                continue
            frame = el.get("frame")
            if not isinstance(frame, dict):
                continue
            fx, fy, fw, fh = frame.get("x", 0), frame.get("y", 0), frame.get("w", 0), frame.get("h", 0)
            if fw <= 0 or fh <= 0:
                continue
            if fx <= x <= fx + fw and fy <= y <= fy + fh:
                area = fw * fh
                if area < best_area:
                    best, best_area = el, area
        if best is None or not best.get("_act_ptr"):
            return None
        with self._lock:
            t0 = time.perf_counter()
            for _ in range(max(1, min(int(count), 3))):
                err = ctypes.c_void_p()
                ok = self._atspi.atspi_action_do_action(best["_act_ptr"], 0, ctypes.byref(err))
                if not ok:
                    return None
            click_ms = (time.perf_counter() - t0) * 1000.0
        frame = best.get("frame")
        pub = [{k: v for k, v in n.items() if k != "_act_ptr"} for n in nodes]
        return {
            "window_title": title,
            "cache_hit": cache_hit,
            "walk_ms": round(walk_ms, 3),
            "click_ms": round(click_ms, 3),
            "role": best.get("role"),
            "label": best.get("label"),
            "frame": frame,
            "click_x": int(x),
            "click_y": int(y),
            "elements": pub,
        }


# ---------------------------------------------------------------------------
# 3. GPU-Native CUDA NCC Cache + Zero-JPEG In-Process Dexter-1-0.8B Engine
# ---------------------------------------------------------------------------

@dataclass
class _GpuAnchor:
    x: int
    y: int
    tpl: torch.Tensor  # (1, 1, H, W) float32 on CUDA
    t_centered: torch.Tensor
    t_norm: float
    radius: int


class GpuNccCache:
    """Blackwell CUDA F.conv2d Normalized Cross-Correlation cache (~0.4 ms, 0 VLM calls!)."""

    def __init__(self, device: torch.device, max_entries: int = 128, rho_threshold: float = 0.90) -> None:
        self.device = device
        self.max_entries = max_entries
        self.rho_threshold = rho_threshold
        self._lock = threading.Lock()
        self._store: OrderedDict[str, _GpuAnchor] = OrderedDict()

    @staticmethod
    def _rgb_chw_to_gray(rgb_chw: torch.Tensor) -> torch.Tensor:
        f = rgb_chw.to(torch.float32)
        return (0.299 * f[0] + 0.587 * f[1] + 0.114 * f[2]).unsqueeze(0).unsqueeze(0)

    def store(self, key: str, rgb_chw_gpu: torch.Tensor, x: int, y: int, radius: int = 24) -> bool:
        _, h, w = rgb_chw_gpu.shape
        r = max(12, min(int(radius), 40))
        x0, y0 = max(0, int(x) - r), max(0, int(y) - r)
        x1, y1 = min(w, int(x) + r), min(h, int(y) + r)
        if (x1 - x0) < 16 or (y1 - y0) < 16:
            return False
        gray = self._rgb_chw_to_gray(rgb_chw_gpu[:, y0:y1, x0:x1])
        if float(gray.std().item()) < 6.0:
            return False
        tc = gray - gray.mean()
        tn = float(torch.sqrt((tc * tc).sum() + 1e-8).item())
        with self._lock:
            self._store[key] = _GpuAnchor(x=int(x), y=int(y), tpl=gray, t_centered=tc, t_norm=tn, radius=r)
            self._store.move_to_end(key)
            while len(self._store) > self.max_entries:
                self._store.popitem(last=False)
        return True

    def locate(self, key: str, rgb_chw_gpu: torch.Tensor, roi_radius: int = 160) -> tuple[int, int, float, float] | None:
        with self._lock:
            anc = self._store.get(key)
            if anc is None:
                return None
            self._store.move_to_end(key)
        t0 = time.perf_counter()
        _, h, w = rgb_chw_gpu.shape
        _, _, kh, kw = anc.tpl.shape
        x0 = max(0, anc.x - roi_radius)
        y0 = max(0, anc.y - roi_radius)
        x1 = min(w, anc.x + roi_radius)
        y1 = min(h, anc.y + roi_radius)
        if (x1 - x0) <= kw or (y1 - y0) <= kh:
            return None
        roi = self._rgb_chw_to_gray(rgb_chw_gpu[:, y0:y1, x0:x1])
        num = F.conv2d(roi, anc.t_centered)
        ones = torch.ones((1, 1, kh, kw), device=self.device, dtype=torch.float32)
        n_pix = float(kh * kw)
        s1 = F.conv2d(roi, ones)
        s2 = F.conv2d(roi * roi, ones)
        var = (s2 - (s1 * s1) / n_pix).clamp_min(1e-8)
        rho_map = num / (torch.sqrt(var) * anc.t_norm)
        idx = int(rho_map.argmax().item())
        oh, ow = rho_map.shape[-2:]
        my, mx = divmod(idx, ow)
        rho = float(rho_map[0, 0, my, mx].item())
        elapsed_ms = (time.perf_counter() - t0) * 1000.0
        if not math.isfinite(rho) or rho < self.rho_threshold:
            return None
        return x0 + mx + kw // 2, y0 + my + kh // 2, round(rho, 4), round(elapsed_ms, 3)


class InProcessDexterEngine:
    """Zero-JPEG, zero-WebSocket in-process Dexter-1-0.8B CUDA Graph engine."""

    def __init__(self, device: str = "cuda:0") -> None:
        self.device = torch.device(device)
        self._lock = threading.Lock()
        self.ncc = GpuNccCache(self.device)
        self.loaded = False
        self.runner: Any = None
        self.model_name = "dexter-1-0.8b"
        self.allow_lazy_load: bool = True
        self.idle_unload_s: float = 300.0
        self.last_used_ts: float = 0.0
        self._reaper_stop = threading.Event()
        self._reaper_thread: threading.Thread | None = None

    def start_reaper(self) -> None:
        if self._reaper_thread is not None or self.idle_unload_s <= 0:
            return
        self._reaper_stop.clear()
        self._reaper_thread = threading.Thread(target=self._reaper_loop, daemon=True, name="vla-idle-reaper")
        self._reaper_thread.start()

    def stop_reaper(self) -> None:
        self._reaper_stop.set()

    def _reaper_loop(self) -> None:
        while not self._reaper_stop.wait(timeout=30.0):
            self.unload_if_idle()

    def unload(self) -> bool:
        with self._lock:
            if not self.loaded and self.runner is None:
                return False
            self.runner = None
            self.loaded = False
        gc.collect()
        try:
            if torch.cuda.is_available():
                torch.cuda.empty_cache()
        except Exception:
            pass
        return True

    def unload_if_idle(self) -> bool:
        if not self.loaded or self.idle_unload_s <= 0:
            return False
        if (time.monotonic() - self.last_used_ts) >= self.idle_unload_s:
            return self.unload()
        return False

    def load(self) -> None:
        dexter_src = "/home/modesty-owner/dexter/server/src"
        if dexter_src not in sys.path:
            sys.path.insert(0, dexter_src)
        from dexter_model.episode import PixelSize
        from dexter_server.runner import ModelRunner, download_model_dir

        model_dir = download_model_dir()
        sizes = (PixelSize(1920, 1080), PixelSize(2048, 1152), PixelSize(1280, 720), PixelSize(800, 600))
        self.runner = ModelRunner.load(model_dir, str(self.device), sizes)
        self.loaded = True
        self.last_used_ts = time.monotonic()
        # Warm up 1920x1080 CUDA Graph so first live user click has 0 compilation latency!
        dummy = torch.full((3, 1080, 1920), 24, dtype=torch.uint8, device=self.device)
        self._infer_gpu_tensor_locked(dummy, "warmup", (0.5, 0.5))

    def _bgr_to_gpu_rgb_chw(self, bgr: np.ndarray) -> tuple[torch.Tensor, float]:
        t0 = time.perf_counter()
        # Direct host -> CUDA DMA + GPU channel flip BGR->RGB + CHW permute (~0.3-1.5 ms!)
        t = torch.from_numpy(np.ascontiguousarray(bgr)).to(self.device, non_blocking=True)
        if t.shape[2] == 4:
            rgb = t[:, :, [2, 1, 0]].permute(2, 0, 1).contiguous()
        else:
            rgb = t[:, :, [2, 1, 0]].permute(2, 0, 1).contiguous()
        return rgb, (time.perf_counter() - t0) * 1000.0

    def _infer_gpu_tensor_locked(
        self, rgb_chw_gpu: torch.Tensor, instruction: str, cursor_norm: tuple[float, float]
    ) -> tuple[float, float, float]:
        from dexter_model.episode import obs_frame_dt
        from dexter_model.inference import PreparedBatch, build_batch_layout

        t0 = time.perf_counter()
        r = self.runner
        n_hist = r.model_config.n_history_cursor_states
        cx, cy = float(cursor_norm[0]), float(cursor_norm[1])
        states = [[cx, cy, 0.0, 0.0, 0.0]] * n_hist
        times = [i * (1.0 / max(1, r.model_config.control_hz)) for i in range(n_hist)]

        source = torch.stack([rgb_chw_gpu, rgb_chw_gpu], dim=0)
        state_raw = torch.tensor(states, dtype=torch.float32, device=self.device)
        img_inputs = r.backend.image_pipeline.build_image_inputs(source, state_raw)
        state_norm = ((state_raw - r._state_mean_gpu) / (r._state_std_gpu + 1e-8)).unsqueeze(0)
        tok_ids, tok_mask = r._get_prompt_tokens_gpu(instruction)
        batch_dict = {
            k: (v.unsqueeze(0) if isinstance(v, torch.Tensor) else v)
            for k, v in img_inputs.items()
        }
        batch_dict["observation.state"] = state_norm
        batch_dict["observation.language.tokens"] = tok_ids
        batch_dict["observation.language.attention_mask"] = tok_mask
        obs_dt = torch.from_numpy(obs_frame_dt([times]))
        layout = build_batch_layout(r._layout_spec, r.backend.rows.stats, batch_dict, obs_dt)
        _, _, _, pointer, _ = r.backend.run_prepared(PreparedBatch(batch_dict, layout, 0.0))
        px, py = float(pointer[0][0]), float(pointer[0][1])
        return px, py, (time.perf_counter() - t0) * 1000.0

    def ground(
        self,
        bgr_frame: np.ndarray,
        instruction: str,
        *,
        cache_key: str,
        cursor_norm: tuple[float, float] = (0.5, 0.5),
        allow_ncc: bool = True,
        allow_cold_load: bool = True,
    ) -> dict[str, Any]:
        if not allow_cold_load and not self.loaded:
            # Loading takes 15 s or more. A caller that can see the screen does better on its own.
            raise RuntimeError("no control has that name; use click <x> <y> from the screenshot")
        h, w = bgr_frame.shape[:2]
        with self._lock:
            rgb_gpu, dma_ms = self._bgr_to_gpu_rgb_chw(bgr_frame)
            if allow_ncc:
                hit = self.ncc.locate(cache_key, rgb_gpu)
                if hit is not None:
                    hx, hy, rho, ncc_ms = hit
                    return {
                        "x": hx,
                        "y": hy,
                        "strategy": "gpu_ncc_cache",
                        "model": "cuda-ncc-roi",
                        "model_calls": 0,
                        "ncc_rho": rho,
                        "dma_ms": round(dma_ms, 3),
                        "inference_ms": round(ncc_ms, 3),
                    }
            if not self.loaded:
                if not self.allow_lazy_load:
                    raise RuntimeError("GPU VLA model disabled (--no-model)")
                self.load()
            self.last_used_ts = time.monotonic()
            px, py, inf_ms = self._infer_gpu_tensor_locked(rgb_gpu, instruction, cursor_norm)
            tx = max(0, min(w - 1, int(round(px * w))))
            ty = max(0, min(h - 1, int(round(py * h))))
            self.ncc.store(cache_key, rgb_gpu, tx, ty)
            return {
                "x": tx,
                "y": ty,
                "strategy": "inprocess_dexter_shm_dma",
                "model": self.model_name,
                "model_calls": 1,
                "dma_ms": round(dma_ms, 3),
                "inference_ms": round(inf_ms, 3),
            }


# ---------------------------------------------------------------------------
# 4. Unified Ghosthand Runtime (Owns :99 Ghost Workspace + :0 Desktop + GPU VLA)
# ---------------------------------------------------------------------------

def _x_socket_alive(path: str) -> bool:
    """True when an X server is accepting connections on this unix socket."""
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    s.settimeout(0.5)
    try:
        s.connect(path)
        return True
    except OSError:
        return False
    finally:
        s.close()


def _resolve_desktop_x11_env() -> dict[str, str]:
    env = os.environ.copy()
    try:
        out = subprocess.check_output(["systemctl", "--user", "show-environment"], text=True, timeout=2.0)
        for line in out.splitlines():
            if "=" in line:
                k, v = line.split("=", 1)
                if k in (
                    "DISPLAY",
                    "XAUTHORITY",
                    "DBUS_SESSION_BUS_ADDRESS",
                    "WAYLAND_DISPLAY",
                    "XDG_SESSION_TYPE",
                    "XDG_RUNTIME_DIR",
                ) and v.strip():
                    env[k] = v.strip()
    except Exception:
        pass
    env.setdefault("DISPLAY", ":0")
    return env


_OVERLAY_WINDOW_MARKERS = (
    "modesty obsidian mouse",
    "modesty-hologram",
    "ghosthand_overlay",
    "ghosthand sight",
)


def _is_overlay_window(win: dict[str, Any]) -> bool:
    title = str(win.get("title") or "").lower()
    app = str(win.get("app_name") or "").lower()
    return any(m in title or m in app for m in _OVERLAY_WINDOW_MARKERS)


def _is_modesty_window(win: dict[str, Any]) -> bool:
    """Modesty's app, its approval card, or its page in a browser. A click there can approve or send something."""
    title = str(win.get("title") or "").strip().lower()
    app = str(win.get("app_name") or "").strip().lower()
    return app.startswith("modesty") or title == "modesty" or title.startswith("modesty ")


class _GuardedInput:
    """Refuses real input while a system prompt would receive it. Moving, reading and focusing still work.

    `check` raises when the input must not be sent, or no more of it. The slow actions also run it on the way.
    """

    _GUARDED = frozenset({"click", "drag", "hold", "scroll", "type_text", "press_key", "hotkey"})
    _SLOW = frozenset({"drag", "hold", "scroll", "type_text"})

    def __init__(
        self, inp: Any, blocked: Callable[[], bool] | None, check: Callable[..., None] | None = None
    ) -> None:
        self._inp, self._blocked, self._check = inp, blocked, check

    def __getattr__(self, name: str) -> Any:
        fn = getattr(self._inp, name)
        if name not in self._GUARDED:
            return fn

        def call(*args: Any, **kwargs: Any) -> Any:
            if self._blocked is not None and self._blocked():
                raise RuntimeError("a system prompt is open on the desktop, so nothing was sent")
            if self._check is not None:
                self._check()
                if name in self._SLOW:
                    kwargs["check"] = self._check
            return fn(*args, **kwargs)

        return call


class UnifiedGhosthand:
    """Single unified daemon owning Xvfb :99, MIT-SHM, XTest, libatspi2, and in-process Dexter."""

    _cancel_seq: int = 0
    _takeover_seq: int = 0
    _stop_lock = threading.Lock()
    _request = threading.local()  # .scope is the ActionScope of the request this thread serves

    def __init__(self, ghost_display: str = DEFAULT_GHOST_DISPLAY, width: int = DEFAULT_WIDTH, height: int = DEFAULT_HEIGHT) -> None:
        self.ghost_display = ghost_display
        self.width = width
        self.height = height
        self.xvfb_proc: subprocess.Popen[bytes] | None = None
        self.wm_proc: subprocess.Popen[bytes] | None = None
        self.launched: dict[int, dict[str, Any]] = {}
        self.last_capture_ms: float = 0.0

        self.ghost_shm: ShmDisplayCapture | None = None
        self.ghost_win_index: FastX11WindowIndex | None = None
        self.ghost_input: DirectXTestInput | None = None

        self.desktop_env = _resolve_desktop_x11_env()
        os.environ["DISPLAY"] = self.desktop_env.get("DISPLAY", ":0")
        if self.desktop_env.get("XAUTHORITY"):
            os.environ["XAUTHORITY"] = self.desktop_env["XAUTHORITY"]
        self.desktop_win_index = FastX11WindowIndex(display=self.desktop_env.get("DISPLAY", ":0"), ttl_s=0.6)
        self._bind_desktop()
        self.desktop_wayland = WaylandShmDesktopCapture(self.desktop_env, idle_timeout_s=30.0)
        self._last_env_refresh_ts: float = time.monotonic()
        self.last_desktop_backend: str = "wayland_pipewire" if self.desktop_wayland.is_wayland else "x11"
        self.atspi = DirectCAtspiEngine()
        self.vision = InProcessDexterEngine("cuda:0" if torch.cuda.is_available() else "cpu")
        self._prewarm_lock = threading.Lock()
        self._prewarm_cache: dict[str, dict[str, Any]] = {}
        self._recent_context: list[dict[str, Any]] = []
        self._pointer_lock = threading.Lock()
        self._pointer_state: dict[str, Any] = {
            "nx": 0.5,
            "ny": 0.5,
            "x": width // 2,
            "y": height // 2,
            "confidence": 0.0,
            "source": "none",
            "gesture": "idle",
            "pinch_strength": 0.0,
            "gaze": None,
            "hand": None,
            "snapped": None,
            "ts": 0.0,
            "workspace": "ghost",
        }
        self._drag_anchor: tuple[int, int] | None = None
        self._reflex_lock = threading.Lock()
        self._last_reflex_bgr: dict[str, np.ndarray] = {}
        self._prefetch_snap: dict[str, tuple[float, int, int, dict[str, Any]]] = {}
        self._coach_lock = threading.Lock()
        self._coach_proc: subprocess.Popen[bytes] | None = None
        self._coach_shm_path = "/dev/shm/ghosthand_coach.json"
        self.state_store = ObservationStateStore(max_entries=64, default_ttl_s=30.0)
        self.idempotency = BoundedIdempotencyStore(records_max=256, ttl_s=300.0)

    def ghost_child_env(self) -> dict[str, str]:
        env = os.environ.copy()
        env.pop("WAYLAND_DISPLAY", None)
        env.pop("XAUTHORITY", None)
        env["DISPLAY"] = self.ghost_display
        env["GDK_BACKEND"] = "x11"
        env["QT_QPA_PLATFORM"] = "xcb"
        env["NO_AT_BRIDGE"] = "0"
        return env

    def _start_xvfb(self) -> None:
        """Start our own Xvfb on the preferred display, or on the next free one.

        Another program (or another user's xvfb-run) can already hold :99. Sharing it is
        never right: it is either unreadable to us or shows someone else's windows.
        """
        preferred = int(self.ghost_display.lstrip(":"))
        for num in [preferred, *(n for n in range(100, 130) if n != preferred)]:
            sock = f"/tmp/.X11-unix/X{num}"
            if _x_socket_alive(sock):
                continue
            proc = subprocess.Popen(
                ["Xvfb", f":{num}", "-screen", "0", f"{self.width}x{self.height}x24", "-nolisten", "tcp",
                 "-noreset", "+extension", "RANDR", "+extension", "XTEST"],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            for _ in range(100):
                if proc.poll() is not None or _x_socket_alive(sock):
                    break
                time.sleep(0.02)
            if proc.poll() is None and _x_socket_alive(sock):
                self.xvfb_proc = proc
                self.ghost_display = f":{num}"
                break
            if proc.poll() is None:
                proc.terminate()
                proc.wait(timeout=2)
        else:
            raise RuntimeError("no free X display for the ghost workspace")
        if num != preferred:
            print(f"display :{preferred} is in use; ghost workspace is on {self.ghost_display}", flush=True)
        # Only this user may connect. Other accounts on this box must not see or drive it.
        env = self.ghost_child_env()
        for rule in (f"+si:localuser:{getpass.getuser()}", "-local:"):
            subprocess.run(["xhost", rule], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=3, check=True)

    def start(self, load_model: bool = True) -> None:
        # 1. Start Xvfb + Openbox
        self._start_xvfb()
        env = self.ghost_child_env()
        if shutil.which("openbox"):
            self.wm_proc = subprocess.Popen(["openbox"], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            time.sleep(0.35)
        # Set root background AFTER openbox connects (and with Xvfb -noreset) so it never resets to #000000
        subprocess.run(["xsetroot", "-solid", "#141b26"], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=3)

        self.ghost_shm = ShmDisplayCapture(self.ghost_display, self.width, self.height)
        self.ghost_win_index = FastX11WindowIndex(display=self.ghost_display, ttl_s=0.3)
        self.ghost_input = DirectXTestInput(display=self.ghost_display)
        if isinstance(self.desktop_input, UinputDesktopInput):
            # Ready before the first click: a new input device takes a moment to be noticed.
            threading.Thread(target=self._prepare_desktop_input, daemon=True, name="desktop-input").start()

        # 2. Load in-process Dexter-1-0.8B on cuda:0 + warm CUDA Graph
        if load_model:
            self.vision.load()

    def stop(self) -> None:
        self.close_apps(all_apps=True)
        for p in (self._coach_proc, self.wm_proc, self.xvfb_proc):
            if p and p.poll() is None:
                p.terminate()
                try:
                    p.wait(timeout=2)
                except Exception:
                    p.kill()
        if self.ghost_shm:
            self.ghost_shm.close()
        if self.ghost_input:
            self.ghost_input.close()
        self.desktop_wayland.close()
        self.desktop_input.close()

    def capture_ghost_jpeg(self, quality: int = JPEG_QUALITY) -> tuple[bytes, float]:
        assert self.ghost_shm is not None
        jpg, ms = self.ghost_shm.grab_jpeg_only(quality=quality)
        self.last_capture_ms = round(ms, 2)
        return jpg, ms

    def capture_workspace_jpeg(self, workspace: str = "ghost", quality: int = JPEG_QUALITY) -> tuple[bytes, float, int, int]:
        ws = (workspace or "ghost").lower()
        if ws == "ghost":
            jpg, ms = self.capture_ghost_jpeg(quality=quality)
            return jpg, ms, int(self.width), int(self.height)
        bgr, ms = self._grab_bgr("desktop")
        h, w = bgr.shape[:2]
        jpg = _encode_model_jpeg(bgr, max_side=max(w, h), quality=quality)
        if not jpg:
            raise RuntimeError("failed to encode desktop JPEG")
        return jpg, ms, int(w), int(h)

    def _build_reflex_payload(
        self,
        bgr: np.ndarray,
        ws: str,
        *,
        max_side: int = 1280,
        quality: int = 72,
        changed: bool = True,
        change_bbox: list[int] | None = None,
        include_image: bool = True,
        roi_crop: bool = False,
        foveate: bool = False,
        zoom_xy: tuple[int, int] | None = None,
        capture_ms: float = 0.0,
    ) -> dict[str, Any]:
        h, w = bgr.shape[:2]
        send_w, send_h = int(w), int(h)
        roi_list: list[int] | None = None
        roi_kind: str | None = None
        src_w, src_h = int(w), int(h)
        ptr = self.get_pointer()
        img_b64: str | None = None
        if include_image:
            src_bgr = bgr
            chosen_roi: tuple[int, int, int, int] | None = None
            if zoom_xy is not None:
                chosen_roi = compute_foveated_roi(w, h, focus_x=zoom_xy[0], focus_y=zoom_xy[1], zoom=True)
                if chosen_roi is not None:
                    roi_kind = "zoom"
            elif roi_crop and change_bbox:
                chosen_roi = compute_delta_roi(w, h, change_bbox)
                if chosen_roi is not None:
                    roi_kind = "delta"
            elif foveate and (float(w) / float(max(1, h))) > 2.2:
                fx: int | None = None
                top = self.resolve_window(ws) if ws == "desktop" else None
                if isinstance(ptr, dict) and ptr.get("fresh") and ptr.get("x") is not None:
                    fx = int(ptr["x"])
                elif top is not None and int(top["bounds"]["w"]) <= w * 0.6:
                    # Look at the window being used. X11 can't tell where the pointer is over Wayland windows.
                    fx = int(top["bounds"]["x"]) + int(top["bounds"]["w"]) // 2
                else:
                    try:
                        inp = self.desktop_input if ws == "desktop" else self.ghost_input
                        if inp is not None:
                            pos = inp.cursor_pos()
                            fx = int(pos[0]) if pos is not None else None
                    except Exception:
                        fx = None
                chosen_roi = compute_foveated_roi(w, h, focus_x=fx, zoom=False)
                if chosen_roi is not None:
                    roi_kind = "foveated"
            if chosen_roi is not None:
                rx0, ry0, rw, rh = chosen_roi
                src_bgr = bgr[ry0 : ry0 + rh, rx0 : rx0 + rw]
                roi_list = [rx0, ry0, rw, rh]
                src_w, src_h = rw, rh
            scaled = _downscale_bgr_for_model(src_bgr, max_side=max_side) if max_side > 0 else src_bgr
            send_h, send_w = int(scaled.shape[0]), int(scaled.shape[1])
            if _TURBOJPEG.available:
                jpg = _TURBOJPEG.encode_bgr_array(scaled, quality=quality)
            else:
                jpg = _encode_model_jpeg(scaled, max_side=0, quality=quality)
            if jpg:
                img_b64 = base64.b64encode(jpg).decode("ascii")
        _, digest, _, _ = self._get_hot_digest(ws, max_age_s=2.0)
        controls = ((digest or {}).get("salient_controls") or [])[:25]
        active_win = None
        try:
            wobj = self.resolve_window(ws)
            if isinstance(wobj, dict):
                active_win = {"title": str(wobj.get("title") or ""), "app_name": str(wobj.get("app_name") or ""), "pid": wobj.get("pid")}
        except Exception:
            active_win = None
        return {
            "ok": True,
            "workspace": ws,
            "display_w": int(w),
            "display_h": int(h),
            "send_w": send_w,
            "send_h": send_h,
            "scale_x": round(float(src_w) / float(max(1, send_w)), 6),
            "scale_y": round(float(src_h) / float(max(1, send_h)), 6),
            "roi": roi_list,
            "roi_kind": roi_kind,
            "changed": bool(changed),
            "change_bbox": change_bbox,
            "cancel_seq": self._cancel_seq,
            "takeover_seq": self._takeover_seq,
            "pointer": ptr,
            "active_window": active_win,
            "salient_controls": controls,
            "image_b64": img_b64,
            "capture_ms": round(capture_ms, 2),
        }

    def reflex_snapshot(
        self,
        workspace: str = "ghost",
        *,
        max_side: int = 1280,
        quality: int = 72,
        prefetch: bool = False,
        use_prefetch: bool = False,
        foveate: bool | None = None,
        zoom_xy: tuple[int, int] | None = None,
        prefetch_ttl_s: float = 3.5,
    ) -> dict[str, Any]:
        """Single collapsed zero-copy MIT-SHM capture + foveated/delta ROI + TurboJPEG + AT-SPI + gaze pointer."""
        ws = (workspace or "ghost").lower()
        eff_foveate = (ws == "desktop") if foveate is None else bool(foveate)
        if use_prefetch and not prefetch and zoom_xy is None:
            with self._reflex_lock:
                cached = self._prefetch_snap.pop(ws, None)
            if cached is not None:
                ts, c_max_side, c_fov, payload = cached
                age_s = time.monotonic() - ts
                if age_s <= prefetch_ttl_s and c_max_side == max_side and bool(c_fov) == eff_foveate:
                    out = dict(payload)
                    out["cancel_seq"] = self._cancel_seq
                    out["takeover_seq"] = self._takeover_seq
                    out["pointer"] = self.get_pointer()
                    out["from_prefetch"] = True
                    out["prefetch_age_ms"] = round(age_s * 1000.0, 2)
                    return out

        t0 = time.perf_counter()
        bgr, _ = self._grab_bgr(ws)
        with self._reflex_lock:
            self._last_reflex_bgr[ws] = bgr.copy()
        payload = self._build_reflex_payload(
            bgr,
            ws,
            max_side=max_side,
            quality=quality,
            changed=True,
            include_image=True,
            roi_crop=False,
            foveate=eff_foveate,
            zoom_xy=zoom_xy,
            capture_ms=(time.perf_counter() - t0) * 1000.0,
        )
        payload["from_prefetch"] = False
        if prefetch:
            with self._reflex_lock:
                self._prefetch_snap[ws] = (time.monotonic(), max_side, int(eff_foveate), payload)
            return {
                "ok": True,
                "prefetched": True,
                "workspace": ws,
                "foveated": payload.get("roi_kind") == "foveated",
                "roi": payload.get("roi"),
                "capture_ms": payload["capture_ms"],
                "controls": len(payload.get("salient_controls") or []),
            }
        return payload

    def reflex_wait_snapshot(
        self,
        workspace: str = "ghost",
        *,
        max_side: int = 960,
        quality: int = 72,
        max_wait_ms: float = 220.0,
        poll_ms: float = 5.0,
        roi_crop: bool = True,
    ) -> dict[str, Any]:
        """Server-side 5ms MIT-SHM settle detector returning delta-ROI or downscaled frame + controls."""
        t0 = time.perf_counter()
        ws = (workspace or "ghost").lower()
        with self._reflex_lock:
            before = self._last_reflex_bgr.get(ws)
        if before is None:
            return self.reflex_snapshot(ws, max_side=max_side, quality=quality)

        after, vdiff, _ = wait_until_settled(
            lambda: self._grab_bgr(ws)[0],
            before,
            max_wait_ms=max(20.0, min(float(max_wait_ms), 1500.0)),
            poll_ms=max(2.0, min(float(poll_ms), 25.0)),
            quiet_frames_needed=2,
        )
        changed = bool((vdiff or {}).get("changed"))
        if changed:
            with self._reflex_lock:
                self._last_reflex_bgr[ws] = after.copy()
        return self._build_reflex_payload(
            after,
            ws,
            max_side=max_side,
            quality=quality,
            changed=changed,
            change_bbox=(vdiff or {}).get("change_bbox"),
            include_image=changed,
            roi_crop=roi_crop,
            capture_ms=(time.perf_counter() - t0) * 1000.0,
        )

    def coach_highlight(
        self,
        *,
        x: int = 0,
        y: int = 0,
        label: str = "",
        kind: str = "coach",
        ttl_s: float = 4.5,
        clear: bool = False,
    ) -> dict[str, Any]:
        """Show (or clear) a lightweight click-through coaching ring or risky-action countdown pill."""
        now = time.time()
        ttl = max(0.2, min(float(ttl_s), 30.0))
        payload = {
            "x": int(x),
            "y": int(y),
            "label": str(label or "")[:140],
            "kind": str(kind or "coach"),
            "expires_at": 0.0 if clear else (now + ttl),
            "clear": bool(clear),
            "ts": now,
        }
        tmp_path = f"{self._coach_shm_path}.tmp.{os.getpid()}"
        with self._coach_lock:
            with open(tmp_path, "w", encoding="utf-8") as fh:
                json.dump(payload, fh)
            os.replace(tmp_path, self._coach_shm_path)
            if not clear:
                if self._coach_proc is None or self._coach_proc.poll() is not None:
                    overlay_py = os.path.join(os.path.dirname(os.path.abspath(__file__)), "ghosthand_overlay.py")
                    py_bin = "/usr/bin/python3" if os.path.exists("/usr/bin/python3") else sys.executable
                    if os.path.exists(overlay_py):
                        env = dict(self.desktop_env)
                        env.setdefault("DISPLAY", ":0")
                        try:
                            self._coach_proc = subprocess.Popen(
                                [py_bin, overlay_py, "--mode", "coach", "--coach-file", self._coach_shm_path],
                                env=env,
                                stdout=subprocess.DEVNULL,
                                stderr=subprocess.DEVNULL,
                                start_new_session=True,
                            )
                        except Exception:
                            self._coach_proc = None
        return {"ok": True, **payload, "ttl_s": round(ttl, 2)}

    def request_stop(self) -> int:
        """End all clicking and typing under way. What starts after this is not affected."""
        with self._stop_lock:
            self._cancel_seq += 1
            return self._cancel_seq

    @contextlib.contextmanager
    def action_scope(
        self, caller_gone: Callable[[], bool] | None = None, *, must_name_window: bool = False
    ) -> Iterator[ActionScope]:
        """Everything this thread does on the screen inside the block belongs to one request."""
        scope = ActionScope(lambda: self._cancel_seq, caller_gone, must_name_window=must_name_window)
        self._request.scope = scope
        try:
            yield scope
        finally:
            self._request.scope = None

    def _current_scope(self) -> ActionScope:
        return getattr(self._request, "scope", None) or ActionScope(lambda: self._cancel_seq)

    def trigger_takeover(self, reason: str = "human_takeover") -> dict[str, Any]:
        """Immediate human-takeover kill-switch (double-Esc or physical mouse nudge)."""
        self.request_stop()
        self._takeover_seq += 1
        try:
            self.coach_highlight(clear=True)
        except Exception:
            pass
        return {
            "ok": True,
            "takeover": True,
            "reason": str(reason or "human_takeover"),
            "takeover_seq": self._takeover_seq,
            "cancel_seq": self._cancel_seq,
        }

    def _bind_desktop(self) -> None:
        """Choose how to see and drive the real desktop. X11 calls miss native Wayland windows."""
        display = self.desktop_env.get("DISPLAY", ":0")
        x11 = DirectXTestInput(display=display)
        self.gnome_windows: GnomeWindows | None = None
        self.desktop_input: DirectXTestInput | UinputDesktopInput = x11
        if self.desktop_env.get("WAYLAND_DISPLAY") and os.access("/dev/uinput", os.W_OK):
            self.gnome_windows = GnomeWindows(self.desktop_env)
            self.desktop_input = UinputDesktopInput(
                lambda: self._workspace_size("desktop"), self.gnome_windows
            )

    def desktop_input_blocked(self) -> bool:
        """True while something else holds the keyboard and mouse, such as a system password prompt.

        The shell then still names a focused window, but that window no longer thinks it is active.
        """
        if self.gnome_windows is None:
            return False
        deadline = time.monotonic() + 0.3  # a window that just came forward needs a moment
        while True:
            self.gnome_windows.invalidate()
            top = next((w for w in self.gnome_windows.list_windows() or [] if w["focused"]), None)
            if top is None or self.atspi.window_active(int(top["pid"])) is not False:
                return False
            if time.monotonic() >= deadline:
                return True
            time.sleep(0.04)

    @staticmethod
    def _cursor_norm(inp: Any, w: int, h: int) -> tuple[float, float]:
        """Pointer position for the vision model, or the middle of the screen when it can't be known."""
        pos = inp.cursor_pos()
        return (pos[0] / max(1, w), pos[1] / max(1, h)) if pos is not None else (0.5, 0.5)

    def _attention_point(
        self, ptr: Any, win: dict[str, Any] | None, w: int, h: int
    ) -> tuple[int, int, bool]:
        """Where to center the desktop close-up, and whether the user is really pointing or looking there."""
        if isinstance(ptr, dict) and ptr.get("fresh") and ptr.get("x") is not None and ptr.get("y") is not None:
            return int(ptr["x"]), int(ptr["y"]), True
        try:
            pos = self.desktop_input.cursor_pos()
        except Exception:
            pos = None
        if pos is not None:
            return int(pos[0]), int(pos[1]), True
        if win is not None:
            b = win["bounds"]
            return int(b["x"]) + int(b["w"]) // 2, int(b["y"]) + int(b["h"]) // 2, False
        return w // 2, h // 2, False

    def _prepare_desktop_input(self) -> None:
        try:
            self.desktop_input.prepare()
        except Exception as err:
            print(f"[ghosthand] desktop input not ready: {err}", flush=True)

    def list_windows(self, workspace: str = "ghost") -> list[dict[str, Any]]:
        if workspace == "desktop" and self.gnome_windows is not None:
            try:
                x11_rows = self.desktop_win_index.list_windows()
            except Exception:
                x11_rows = []
            rows = self.gnome_windows.list_windows({r["pid"]: r["app_name"] for r in x11_rows if r.get("app_name")})
            if rows is not None:
                return rows
            return x11_rows
        idx = self.ghost_win_index if workspace == "ghost" else self.desktop_win_index
        if idx is None:
            return []
        try:
            return idx.list_windows()
        except Exception:
            return []

    def _workspace_size(self, workspace: str) -> tuple[int, int]:
        ws = (workspace or "ghost").lower()
        if ws == "desktop":
            try:
                dw, dh = self.desktop_win_index.display_size()
                if dw > 0 and dh > 0:
                    return int(dw), int(dh)
            except Exception:
                pass
        return int(self.width), int(self.height)

    def resolve_window(self, workspace: str, window_title: str | None = None, pid: int | None = None) -> dict[str, Any] | None:
        wins = self.list_windows(workspace)
        needle = (window_title or "").strip().lower()
        filter_overlays = (workspace or "").lower() == "desktop" and not needle and pid is None
        matches: list[tuple[int, dict[str, Any]]] = []
        for w in wins:
            if pid is not None and w.get("pid") != pid:
                continue
            if filter_overlays and _is_overlay_window(w):
                continue
            if needle and needle not in str(w.get("title") or "").lower() and needle not in str(w.get("app_name") or "").lower():
                continue
            matches.append((int(w.get("z_index") or 0), w))
        if matches:
            matches.sort(key=lambda pair: pair[0], reverse=True)
            return matches[0][1]
        if window_title is None and pid is None and wins:
            non_ov = [w for w in wins if not (filter_overlays and _is_overlay_window(w))]
            if not non_ov:
                return None
            return sorted(non_ov, key=lambda w: int(w.get("z_index") or 0), reverse=True)[0]
        return None

    def launch_app(self, command: str, args: list[str] | None = None, workspace: str = "ghost") -> dict[str, Any]:
        cmd = [command] + [str(a) for a in (args or [])] if args else shlex.split(command)
        if not cmd:
            raise ValueError("command must be non-empty")
        if workspace == "ghost" and os.path.basename(cmd[0]) in ("gnome-terminal", "terminal") and shutil.which("alacritty"):
            cmd = ["alacritty"] + cmd[1:]
        elif workspace == "ghost" and os.path.basename(cmd[0]) == "alacritty" and not shutil.which("alacritty") and shutil.which("xterm"):
            cmd = ["xterm"] + cmd[1:]
        env = self.ghost_child_env() if workspace == "ghost" else dict(self.desktop_env, GDK_BACKEND="x11", QT_QPA_PLATFORM="xcb")
        env.pop("WAYLAND_DISPLAY", None)
        proc = subprocess.Popen(cmd, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)
        self.launched[proc.pid] = {"pid": proc.pid, "cmd": cmd, "workspace": workspace, "proc": proc, "started_at": time.time()}
        if self.ghost_win_index and workspace == "ghost":
            self.ghost_win_index.invalidate()
        # Wait up to 1.5s for the first mapped window to appear so follow-up steps never race launch!
        deadline = time.monotonic() + 1.5
        mapped_win = None
        while time.monotonic() < deadline:
            w = self.resolve_window(workspace, pid=proc.pid)
            if w is not None:
                mapped_win = w
                break
            time.sleep(0.05)
        return {
            "ok": True,
            "pid": proc.pid,
            "cmd": cmd,
            "workspace": workspace,
            "window": mapped_win,
            "viewer_url": f"http://{DEFAULT_HOST}:{DEFAULT_PORT}/",
        }

    def close_apps(self, pid: int | None = None, all_apps: bool = False) -> dict[str, Any]:
        closed: list[int] = []
        targets = list(self.launched.keys()) if all_apps else ([int(pid)] if pid is not None else [])
        for p in targets:
            entry = self.launched.pop(p, None)
            try:
                os.killpg(p, signal.SIGTERM)
                closed.append(p)
            except Exception:
                if entry:
                    try:
                        entry["proc"].terminate()
                        closed.append(p)
                    except Exception:
                        pass
        if self.ghost_win_index:
            self.ghost_win_index.invalidate()
        return {"ok": True, "closed": closed}

    def _maybe_refresh_desktop_env(self) -> None:
        now = time.monotonic()
        if (now - self._last_env_refresh_ts) < 8.0:
            return
        self._last_env_refresh_ts = now
        fresh = _resolve_desktop_x11_env()
        changed = any(
            fresh.get(k) != self.desktop_env.get(k)
            for k in ("WAYLAND_DISPLAY", "XDG_SESSION_TYPE", "XAUTHORITY", "DISPLAY")
        )
        if not changed:
            return
        self.desktop_env = fresh
        os.environ["DISPLAY"] = fresh.get("DISPLAY", ":0")
        if fresh.get("XAUTHORITY"):
            os.environ["XAUTHORITY"] = fresh["XAUTHORITY"]
        self.desktop_win_index = FastX11WindowIndex(display=fresh.get("DISPLAY", ":0"), ttl_s=0.6)
        self.desktop_input.close()
        self._bind_desktop()
        self.desktop_wayland = WaylandShmDesktopCapture(self.desktop_env, idle_timeout_s=30.0)

    def _grab_bgr(self, workspace: str) -> tuple[np.ndarray, float]:
        if workspace == "ghost":
            assert self.ghost_shm is not None
            return self.ghost_shm.grab_bgr()
        dw, dh = self._workspace_size("desktop")
        # 1. Native Wayland compositor capture via Mutter ScreenCast -> PipeWire -> /dev/shm
        #    Captures ALL Wayland + XWayland windows across the full desktop (e.g. 5120x1440 -> 4096x1152 logical)
        wl_cap = getattr(self, "desktop_wayland", None)
        if wl_cap is None or not wl_cap.is_wayland:
            self._maybe_refresh_desktop_env()
            wl_cap = getattr(self, "desktop_wayland", None)
        if wl_cap is not None and wl_cap.is_wayland:
            wl_res = wl_cap.grab_bgr(target_w=dw, target_h=dh)
            if wl_res is not None:
                self.last_desktop_backend = "wayland_pipewire"
                return wl_res
            self._maybe_refresh_desktop_env()
        # 2. X11 fallback (non-Wayland sessions or if Mutter ScreenCast is unavailable)
        t0 = time.perf_counter()
        self.last_desktop_backend = "x11"
        wins = self.desktop_win_index.list_windows()  # this path needs X11 window ids
        import dexter_pointer_mcp as _dpm  # reuse FastX11Capture cleanly
        fx = _dpm.FastX11Capture(display=self.desktop_env.get("DISPLAY", ":0"))
        canvas = np.full((dh, dw, 3), 24, dtype=np.uint8)
        for w in sorted(wins, key=lambda item: int(item.get("z_index") or 0)):
            try:
                pil, _, _ = fx.capture_window(int(w["window_id"]))
                arr = np.asarray(pil, dtype=np.uint8)[:, :, ::-1]
                b = w["bounds"]
                x0, y0 = max(0, int(b["x"])), max(0, int(b["y"]))
                cw = min(arr.shape[1], canvas.shape[1] - x0)
                ch = min(arr.shape[0], canvas.shape[0] - y0)
                if cw > 0 and ch > 0:
                    canvas[y0 : y0 + ch, x0 : x0 + cw] = arr[:ch, :cw]
            except Exception:
                continue
        return canvas, (time.perf_counter() - t0) * 1000.0

    def _in_front(self, window_id: int) -> bool:
        assert self.gnome_windows is not None
        self.gnome_windows.invalidate()
        rows = self.gnome_windows.list_windows() or []
        return any(w["focused"] and w["window_id"] == window_id for w in rows)

    def _keyboard_window(
        self, inp: Any, scope: ActionScope, title: str | None, pid: int | None
    ) -> dict[str, Any] | None:
        """The desktop window the keys are meant for, brought to the front. None if the desktop can't say."""
        rows = self.list_windows("desktop")
        front = next((w for w in rows if w.get("focused")), None)
        if title or pid is not None:
            win = self.resolve_window("desktop", window_title=title, pid=pid)
            if win is None:
                raise RuntimeError(f"Window not found for typing (title={title!r}, pid={pid!r})")
        elif scope.window is not None:
            # An earlier step may have opened another window of the same app, such as a dialog.
            win = front if front is not None and front["pid"] == scope.window["pid"] else scope.window
        elif scope.must_name_window:
            raise RuntimeError(
                "say which window this is for with window_title or pid. Another window may be in front by now, "
                "so nothing was sent"
            )
        else:
            return front
        if "focused" not in win:  # plain X11 does not say which window is in front
            inp.focus_window(int(win["window_id"]))
            return None
        if not win["focused"]:
            inp.focus_window(int(win["window_id"]))
            deadline = time.monotonic() + 0.3
            while not self._in_front(int(win["window_id"])) and time.monotonic() < deadline:
                time.sleep(0.03)
        return win

    def _keyboard_check(self, scope: ActionScope, win: dict[str, Any] | None) -> Callable[..., None]:
        """Run before each character. Raises on a stop, or once `win` is not the window that gets the keys."""
        looked_at = 0.0

        def check(ch: str = "\n") -> None:
            nonlocal looked_at
            scope.check()
            # Enter and Tab can send or submit, so look right before those. Asking takes a few ms.
            if win is None or (ch not in "\n\t" and time.monotonic() - looked_at < 0.04):
                return
            if not self._in_front(int(win["window_id"])):
                raise InputStopped(f"{win['title']!r} is not the window in front, so no more keys were sent")
            looked_at = time.monotonic()

        return check

    def _aim_click(
        self,
        inp: Any,
        step: dict[str, Any],
        scope: ActionScope,
        win: dict[str, Any] | None,
        *,
        named: bool,
        background: bool,
    ) -> None:
        """Before a real click on the desktop: bring a named window forward, and keep an agent out of Modesty."""
        by_position = step.get("x") is not None and step.get("y") is not None
        if named:
            if win is None:
                raise RuntimeError("Window not found for the click, so nothing was clicked")
            if by_position and not background and not win.get("focused"):
                inp.focus_window(int(win["window_id"]))
            return
        if not scope.must_name_window or scope.window is not None:
            return
        if by_position:
            x, y = int(step["x"]), int(step["y"])
            under = [
                w for w in self.list_windows("desktop")
                if not _is_overlay_window(w)
                and 0 <= x - w["bounds"]["x"] < w["bounds"]["w"]
                and 0 <= y - w["bounds"]["y"] < w["bounds"]["h"]
            ]
            win = max(under, key=lambda w: int(w.get("z_index") or 0), default=None)
        if win is not None and _is_modesty_window(win):
            raise RuntimeError(
                "Modesty's own window is in front there, so nothing was clicked. Pass window_title or pid for the "
                "window you mean"
            )

    def _exec_single_step(
        self,
        step: dict[str, Any],
        *,
        workspace: str,
        default_title: str | None,
        default_pid: int | None,
        mode: str = "drive",
    ) -> dict[str, Any]:
        action = str(step.get("action") or "click").strip().lower()
        title = step.get("window_title") or default_title
        pid = step.get("pid") if step.get("pid") is not None else default_pid
        eff_mode = str(step.get("mode") or mode or "drive").strip().lower()
        inp = self.ghost_input if workspace == "ghost" else self.desktop_input
        assert inp is not None

        scope = self._current_scope()
        scope.check()
        real_desktop = workspace == "desktop" and eff_mode != "coach"
        if real_desktop and self.gnome_windows is not None:
            self.gnome_windows.invalidate()  # which window is in front must be true now, not 0.3 s ago
        raw, blocked = inp, self.desktop_input_blocked if real_desktop else None
        inp = _GuardedInput(raw, blocked, scope.check)

        if action == "sleep":
            ms = max(0, min(int(step.get("ms") or 100), 10000))
            wait_checked(ms / 1000.0, scope.check)
            return {"action": "sleep", "ok": True, "ms": ms}

        if action == "launch":
            cmd = str(step.get("command") or step.get("app") or "").strip()
            res = self.launch_app(cmd, step.get("args"), workspace=workspace)
            return {"action": "launch", **res}

        if action == "close":
            res = self.close_apps(pid=step.get("pid"), all_apps=bool(step.get("all")))
            return {"action": "close", **res}

        if action == "focus":
            w = self.resolve_window(workspace, window_title=title, pid=pid)
            if w is None:
                raise RuntimeError(f"Window not found for focus (title={title!r}, pid={pid!r})")
            ms = inp.focus_window(int(w["window_id"]))
            scope.window = w
            return {"action": "focus", "ok": True, "window": w["title"], "dispatch_ms": round(ms, 3)}

        if real_desktop and action in ("type", "type_text", "key", "press_key", "hotkey"):
            win = self._keyboard_window(raw, scope, title, pid)
            inp = _GuardedInput(raw, blocked, self._keyboard_check(scope, win))

        if action in ("type", "type_text"):
            text = str(step.get("text") or "")
            if workspace == "ghost":
                w = self.resolve_window(workspace, window_title=title, pid=pid)
                if w is None and (title or pid is not None):
                    raise RuntimeError(f"Window not found for typing (title={title!r}, pid={pid!r})")
                if w is not None:
                    inp.focus_window(int(w["window_id"]))
            ms = inp.type_text(text)
            return {"action": "type", "ok": True, "chars": len(text), "delivery": inp.delivery, "dispatch_ms": round(ms, 3)}

        if action in ("key", "press_key"):
            key = str(step.get("key") or "").strip()
            ms = inp.press_key(key, modifiers=step.get("modifiers"))
            return {"action": "key", "ok": True, "key": key, "delivery": inp.delivery, "dispatch_ms": round(ms, 3)}

        if action == "hotkey":
            keys = [str(k) for k in (step.get("keys") or [])]
            ms = inp.hotkey(keys)
            return {"action": "hotkey", "ok": True, "keys": keys, "delivery": inp.delivery, "dispatch_ms": round(ms, 3)}

        if action == "scroll":
            ticks = int(step.get("ticks") or step.get("delta") or -3)
            cx, cy = int(step.get("x") or self.width // 2), int(step.get("y") or self.height // 2)
            ms = inp.scroll(cx, cy, ticks)
            return {"action": "scroll", "ok": True, "ticks": ticks, "dispatch_ms": round(ms, 3)}

        if action == "drag":
            ms = inp.drag(int(step["x1"]), int(step["y1"]), int(step["x2"]), int(step["y2"]))
            return {"action": "drag", "ok": True, "dispatch_ms": round(ms, 3)}

        if action in ("move", "hover"):
            cx, cy = int(step.get("x") or self.width // 2), int(step.get("y") or self.height // 2)
            ms = inp.move(cx, cy)
            return {"action": "move", "ok": True, "x": cx, "y": cy, "dispatch_ms": round(ms, 3)}

        if action in ("hold", "long_press"):
            btn = step.get("button") or "left"
            btn = "right" if btn == "right" else ("middle" if btn == "middle" else "left")
            cx, cy = int(step.get("x") or self.width // 2), int(step.get("y") or self.height // 2)
            ms_hold = max(50, min(int(step.get("ms") or 500), 5000))
            ms = inp.hold(cx, cy, button=btn, ms=ms_hold)
            return {"action": "hold", "ok": True, "button": btn, "ms": ms_hold, "dispatch_ms": round(ms, 3)}

        if action in ("click", "double_click", "right_click", "middle_click", "act"):
            button = "right" if action == "right_click" else ("middle" if action == "middle_click" else "left")
            count = 2 if action == "double_click" else 1
            instr = str(step.get("instruction") or "").strip()
            target_text = step.get("target_text")
            strategy_req = str(step.get("strategy") or "auto").lower()
            win = self.resolve_window(workspace, window_title=title, pid=pid)
            if real_desktop:
                named = bool(title) or pid is not None
                self._aim_click(raw, step, scope, win, named=named, background=eff_mode == "background")

            # Coach / Dry-Run mode: resolve exact target pixels and draw an on-screen highlight instead of clicking!
            if eff_mode == "coach":
                label = str(target_text or instr or "Click here").strip()
                if step.get("x") is not None and step.get("y") is not None:
                    tx, ty = int(step["x"]), int(step["y"])
                    self.coach_highlight(x=tx, y=ty, label=label, kind="coach", ttl_s=float(step.get("ttl_s") or 5.0))
                    return {
                        "action": action, "ok": True, "mode": "coach", "strategy": "direct_xy",
                        "delivery": "coach_overlay", "click_x": tx, "click_y": ty, "label": label,
                        "observation_ms": 0.0, "inference_ms": 0.0, "dispatch_ms": 0.0,
                    }
                if strategy_req in ("auto", "ax") and win is not None and self.atspi.available:
                    cands = _extract_candidates(instr, target_text)
                    hit = self.atspi.find_best(int(win["pid"]), cands)
                    if hit is not None:
                        lbl = str(hit.get("label") or label)
                        self.coach_highlight(x=hit["click_x"], y=hit["click_y"], label=lbl, kind="coach", ttl_s=float(step.get("ttl_s") or 5.0))
                        return {
                            "action": action, "ok": True, "mode": "coach", "strategy": "direct_c_atspi",
                            "delivery": "coach_overlay", "element": {"role": hit["role"], "label": hit["label"]},
                            "click_x": hit["click_x"], "click_y": hit["click_y"], "label": lbl,
                            "observation_ms": hit["walk_ms"], "inference_ms": 0.0, "dispatch_ms": 0.0,
                            "_elements": hit["elements"],
                        }
                bgr, grab_ms = self._grab_bgr(workspace)
                h, w = bgr.shape[:2]
                cache_key = f"{workspace}:{str(title or (win or {}).get('title') or 'root').lower()}:{instr.lower()}"
                g = self.vision.ground(
                    bgr,
                    instr or "Locate the target",
                    cache_key=cache_key,
                    cursor_norm=self._cursor_norm(inp, w, h),
                    allow_ncc=(strategy_req != "dexter"),
                    allow_cold_load=bool(step.get("allow_cold_load", True)),
                )
                tx, ty = int(g["x"]), int(g["y"])
                self.coach_highlight(x=tx, y=ty, label=label, kind="coach", ttl_s=float(step.get("ttl_s") or 5.0))
                return {
                    "action": action, "ok": True, "mode": "coach", "strategy": g["strategy"],
                    "model": g["model"], "model_calls": g["model_calls"], "delivery": "coach_overlay",
                    "click_x": tx, "click_y": ty, "label": label,
                    "observation_ms": round(grab_ms + g["dma_ms"], 3),
                    "inference_ms": g["inference_ms"], "dispatch_ms": 0.0,
                }

            # Direct coordinates shortcut
            if step.get("x") is not None and step.get("y") is not None:
                tx, ty = int(step["x"]), int(step["y"])
                # Background mode on desktop: try zero-cursor-hijack AT-SPI click_at first, else save+restore cursor!
                if eff_mode == "background" and workspace == "desktop" and button == "left":
                    if win is not None and self.atspi.available:
                        hit = self.atspi.click_at(int(win["pid"]), tx, ty, count=count)
                        if hit is not None:
                            return {
                                "action": action, "ok": True, "mode": "background",
                                "strategy": "atspi_xy_background", "delivery": "background",
                                "element": {"role": hit["role"], "label": hit["label"]},
                                "click_x": tx, "click_y": ty,
                                "observation_ms": hit["walk_ms"], "inference_ms": 0.0, "dispatch_ms": hit["click_ms"],
                                "_elements": hit["elements"],
                            }
                    saved = inp.cursor_pos()
                    ms = inp.click(tx, ty, button=button, count=count)
                    if saved is not None:
                        try:
                            inp.move(*saved)
                        except Exception:
                            pass
                    return {
                        "action": action, "ok": True, "mode": "background", "strategy": "direct_xy_restore",
                        "delivery": f"{inp.delivery}_restored", "click_x": tx, "click_y": ty,
                        "observation_ms": 0.0, "inference_ms": 0.0, "dispatch_ms": round(ms, 3),
                    }
                ms = inp.click(tx, ty, button=button, count=count)
                return {
                    "action": action, "ok": True, "strategy": "direct_xy", "delivery": inp.delivery,
                    "click_x": tx, "click_y": ty,
                    "observation_ms": 0.0, "inference_ms": 0.0, "dispatch_ms": round(ms, 3),
                }

            # 1. Try Direct C libatspi2 (~0.1 ms background click!) on desktop or when PID has AT-SPI
            if strategy_req in ("auto", "ax") and button == "left" and win is not None and self.atspi.available:
                cands = _extract_candidates(instr, target_text)
                hit = self.atspi.click_best(int(win["pid"]), cands, count=count)
                if hit is not None:
                    return {
                        "action": action, "ok": True, "strategy": "direct_c_atspi", "delivery": "background",
                        "element": {"role": hit["role"], "label": hit["label"]},
                        "click_x": hit["click_x"], "click_y": hit["click_y"],
                        "observation_ms": hit["walk_ms"], "inference_ms": 0.0, "dispatch_ms": hit["click_ms"],
                        "_elements": hit["elements"],
                    }

            # 2. Zero-JPEG MIT-SHM -> CUDA DMA -> GPU NCC Cache (~0.4 ms) -> In-Process Dexter CUDA Graph (~30 ms)
            bgr, grab_ms = self._grab_bgr(workspace)
            h, w = bgr.shape[:2]
            cache_key = f"{workspace}:{str(title or (win or {}).get('title') or 'root').lower()}:{instr.lower()}"
            g = self.vision.ground(
                bgr,
                instr or "Click the target",
                cache_key=cache_key,
                cursor_norm=self._cursor_norm(inp, w, h),
                allow_ncc=(strategy_req != "dexter"),
                allow_cold_load=bool(step.get("allow_cold_load", True)),
            )
            tx, ty = int(g["x"]), int(g["y"])
            if win is not None and (workspace == "ghost" or ((title or pid is not None) and not win.get("focused"))):
                inp.focus_window(int(win["window_id"]))
            saved_pos = inp.cursor_pos() if (eff_mode == "background" and workspace == "desktop") else None
            disp_ms = inp.click(tx, ty, button=button, count=count)
            if saved_pos is not None:
                try:
                    inp.move(saved_pos[0], saved_pos[1])
                except Exception:
                    pass
            return {
                "action": action, "ok": True,
                "strategy": g["strategy"], "model": g["model"], "model_calls": g["model_calls"],
                "ncc_rho": g.get("ncc_rho"),
                "delivery": inp.delivery + ("_restored" if saved_pos is not None else ""),
                "click_x": tx, "click_y": ty,
                "observation_ms": round(grab_ms + g["dma_ms"], 3),
                "inference_ms": g["inference_ms"],
                "dispatch_ms": round(disp_ms, 3),
            }

        raise ValueError(f"Unsupported action: {action!r}")

    # ------------------------------------------------------------------
    # Multimodal Eye-Gaze + Hand-Pointing + Magnetic AT-SPI Snapper
    # ------------------------------------------------------------------

    def _workspace_dims(self, workspace: str) -> tuple[int, int]:
        if workspace == "desktop":
            try:
                dw, dh = self.desktop_win_index.display_size()
                if dw > 0 and dh > 0:
                    return int(dw), int(dh)
            except Exception:
                pass
        return int(self.width), int(self.height)

    def snap_pointer_to_control(
        self,
        nx: float,
        ny: float,
        *,
        workspace: str = "ghost",
        source: str = "gaze",
    ) -> dict[str, Any] | None:
        """Magnetically snap normalized eye/hand coordinates to the closest salient UI control."""
        sw, sh = self._workspace_dims(workspace)
        px = max(0, min(sw - 1, int(round(nx * sw))))
        py = max(0, min(sh - 1, int(round(ny * sh))))
        snap_radius = 150.0 if source == "gaze" else 100.0
        _, digest, _, _ = self._get_hot_digest(workspace, max_age_s=2.0)
        controls = (digest or {}).get("salient_controls") or []
        best: dict[str, Any] | None = None
        best_dist = snap_radius + 1.0
        for ctrl in controls:
            cx, cy = ctrl.get("cx"), ctrl.get("cy")
            if not isinstance(cx, (int, float)) or not isinstance(cy, (int, float)):
                frame = ctrl.get("frame")
                if isinstance(frame, dict) and frame.get("w", 0) > 0 and frame.get("h", 0) > 0:
                    cx = frame["x"] + frame["w"] * 0.5
                    cy = frame["y"] + frame["h"] * 0.5
                else:
                    continue
            # Prefer exact hit inside bounding box (dist = 0)
            frame = ctrl.get("frame")
            if isinstance(frame, dict):
                fx, fy, fw, fh = frame.get("x", 0), frame.get("y", 0), frame.get("w", 0), frame.get("h", 0)
                if fx <= px <= fx + fw and fy <= py <= fy + fh:
                    dist = 0.0
                else:
                    dist = math.hypot(px - float(cx), py - float(cy))
            else:
                dist = math.hypot(px - float(cx), py - float(cy))
            if dist < best_dist:
                best_dist = dist
                best = {
                    "label": ctrl.get("label") or ctrl.get("value") or "",
                    "role": ctrl.get("role") or "",
                    "cx": int(round(float(cx))),
                    "cy": int(round(float(cy))),
                    "frame": frame,
                    "distance_px": round(dist, 1),
                    "snap_confidence": round(max(0.0, 1.0 - dist / max(snap_radius, 1.0)), 3),
                }
        return best

    def update_pointer(self, body: dict[str, Any]) -> dict[str, Any]:
        """Ingest live 30-60 Hz eye-gaze / hand-pointing coordinates and optional gestures."""
        nx = max(0.0, min(1.0, float(body.get("nx", 0.5))))
        ny = max(0.0, min(1.0, float(body.get("ny", 0.5))))
        ws = str(body.get("workspace") or "ghost").lower()
        source = str(body.get("source") or "gaze")
        conf = max(0.0, min(1.0, float(body.get("confidence", 0.8))))
        gesture = str(body.get("gesture") or "idle")
        pinch_strength = max(0.0, min(1.0, float(body.get("pinch_strength", 0.0))))
        gesture_click = bool(body.get("gesture_click", False))

        sw, sh = self._workspace_dims(ws)
        px = max(0, min(sw - 1, int(round(nx * sw))))
        py = max(0, min(sh - 1, int(round(ny * sh))))
        snapped = self.snap_pointer_to_control(nx, ny, workspace=ws, source=source) if conf >= 0.25 else None

        state = {
            "nx": round(nx, 4),
            "ny": round(ny, 4),
            "x": px,
            "y": py,
            "confidence": round(conf, 3),
            "source": source,
            "gesture": gesture,
            "pinch_strength": round(pinch_strength, 3),
            "gaze": body.get("gaze"),
            "hand": body.get("hand"),
            "snapped": snapped,
            "ts": time.monotonic(),
            "workspace": ws,
        }
        with self._pointer_lock:
            self._pointer_state = state

        triggered: dict[str, Any] | None = None
        if gesture == "open_palm_stop":
            self.request_stop()
            triggered = {"action": "cancel", "ok": True, "earcon": "stop"}
        elif gesture_click and gesture == "pinch_click" and conf >= 0.35:
            tx = int(snapped["cx"]) if snapped else px
            ty = int(snapped["cy"]) if snapped else py
            self._drag_anchor = (tx, ty)
            step = (
                {"action": "click", "target_text": snapped["label"], "instruction": f"click {snapped['label']}"}
                if snapped and snapped.get("label")
                else {"action": "click", "x": tx, "y": ty}
            )
            try:
                res = self._exec_single_step(step, workspace=ws, default_title=None, default_pid=None)
                res.pop("_elements", None)
                triggered = {"action": "pinch_click", "ok": bool(res.get("ok", True)), "snapped": snapped, "res": res, "earcon": "confirm"}
            except Exception as err:
                triggered = {"action": "pinch_click", "ok": False, "error": str(err), "earcon": "error"}

        return {"ok": True, "pointer": state, "triggered": triggered}

    def get_pointer(self, max_age_s: float = 3.0) -> dict[str, Any]:
        with self._pointer_lock:
            st = dict(self._pointer_state)
        age = max(0.0, time.monotonic() - float(st.get("ts") or 0.0)) if st.get("ts") else 9999.0
        st["age_ms"] = round(age * 1000.0, 1)
        st["fresh"] = age <= max_age_s and float(st.get("confidence") or 0.0) >= 0.2
        ws = str(st.get("workspace") or "ghost")
        try:
            win = self.resolve_window(ws)
        except Exception:
            win = None
        if win is not None:
            st["window"] = {"title": win.get("title") or "", "pid": win.get("pid")}
        st["takeover_seq"] = getattr(self, "_takeover_seq", 0)
        return st

    def sight_read_region(
        self,
        *,
        x: int | None = None,
        y: int | None = None,
        radius: int = 320,
        workspace: str = "ghost",
        include_image: bool = False,
    ) -> dict[str, Any]:
        """Foveated read-only inspection around the user's eye-gaze / fingertip pointer.

        Collects AT-SPI controls and visible text inside `[x-radius, x+radius] x [y-radius, y+radius]`
        using the real workspace dimensions (`4096x1152` on desktop, `1920x1080` on ghost) and optionally
        returns a sharp foveated JPEG crop centered directly on `(x, y)` with a gaze reticle.
        """
        t0 = time.perf_counter()
        ws = (workspace or "ghost").lower()
        dw, dh = self._workspace_size(ws)
        ptr = self.get_pointer(max_age_s=5.0)
        if x is not None and y is not None:
            cx, cy = int(x), int(y)
        elif ptr.get("fresh") and ptr.get("x") is not None and ptr.get("y") is not None:
            cx, cy = int(ptr["x"]), int(ptr["y"])
        elif ptr.get("nx") is not None and ptr.get("ny") is not None and ptr.get("source") != "none":
            cx, cy = int(round(float(ptr["nx"]) * dw)), int(round(float(ptr["ny"]) * dh))
        else:
            cx, cy = dw // 2, dh // 2
        cx = max(0, min(dw - 1, cx))
        cy = max(0, min(dh - 1, cy))
        r = max(80, min(int(radius), 640))
        x0, y0 = max(0, cx - r), max(0, cy - r)
        x1, y1 = min(dw, cx + r), min(dh, cy + r)

        target_win = self.resolve_window(ws)
        nearby: list[dict[str, Any]] = []
        texts: list[str] = []
        if target_win is not None and self.atspi.available:
            _, nodes, _, _ = self.atspi.get_nodes(int(target_win["pid"]))
            for n in nodes:
                frame = n.get("frame")
                if not isinstance(frame, dict):
                    continue
                ncx = frame.get("x", 0) + frame.get("w", 0) * 0.5
                ncy = frame.get("y", 0) + frame.get("h", 0) * 0.5
                if x0 <= ncx <= x1 and y0 <= ncy <= y1:
                    dist = round(math.hypot(ncx - cx, ncy - cy), 1)
                    lbl = str(n.get("label") or "").strip()
                    val = str(n.get("value") or "").strip()
                    nearby.append({
                        "role": n.get("role") or "",
                        "label": lbl,
                        "value": val[:160],
                        "cx": int(round(ncx)),
                        "cy": int(round(ncy)),
                        "distance_px": dist,
                    })
                    for txt in (lbl, val):
                        if txt and txt not in texts and len(texts) < 12:
                            texts.append(txt[:160])
            nearby.sort(key=lambda item: item["distance_px"])

        snapped = ptr.get("snapped") or self.snap_pointer_to_control(
            cx / float(max(1, dw)),
            cy / float(max(1, dh)),
            workspace=ws,
            source=str(ptr.get("source") or "gaze"),
        )
        crop_b64: str | None = None
        crop_roi: list[int] | None = None
        if include_image:
            try:
                bgr, _ = self._grab_bgr(ws)
                bh, bw = bgr.shape[:2]
                # Use a readable 960x640 (or >= 2*r) foveated window around gaze point
                cw = min(bw, max(960, r * 2))
                ch = min(bh, max(640, r * 2))
                sx = int(round(cx * (bw / float(max(1, dw)))))
                sy = int(round(cy * (bh / float(max(1, dh)))))
                rx0 = max(0, min(bw - cw, sx - cw // 2))
                ry0 = max(0, min(bh - ch, sy - ch // 2))
                crop = bgr[ry0 : ry0 + ch, rx0 : rx0 + cw]
                annotated = draw_gaze_reticle_bgr(crop, sx - rx0, sy - ry0)
                jpg = _encode_model_jpeg(annotated, max_side=960, quality=84)
                if jpg:
                    crop_b64 = base64.b64encode(jpg).decode("ascii")
                    crop_roi = [rx0, ry0, cw, ch]
            except Exception:
                crop_b64 = None
        out: dict[str, Any] = {
            "ok": True,
            "workspace": ws,
            "display_w": dw,
            "display_h": dh,
            "capture_backend": getattr(self, "last_desktop_backend", "x11") if ws == "desktop" else "mit_shm",
            "region": {"x": cx, "y": cy, "radius": r, "bbox": [x0, y0, x1, y1], "crop_roi": crop_roi},
            "window": {"title": target_win.get("title") or "", "pid": target_win.get("pid")} if target_win else None,
            "pointer": ptr,
            "snapped": snapped,
            "nearby_controls": nearby[:12],
            "controls": nearby[:12],
            "nearby_text": texts,
            "ocr_text": " | ".join(texts),
            "read_ms": round((time.perf_counter() - t0) * 1000.0, 2),
        }
        if crop_b64 is not None:
            out["image_b64"] = crop_b64
        return out

    def _resolve_deictic_step(self, goal: str, workspace: str) -> tuple[dict[str, Any], dict[str, Any]] | None:
        """Resolve voice commands with pointing/gaze words ('click that', 'type foo here', 'scroll there')."""
        low = goal.strip().lower().rstrip(".!?")
        deictic_re = re.compile(r"\b(this|that|here|there|it)\b", re.I)
        if not deictic_re.search(low):
            return None
        ptr = self.get_pointer(max_age_s=4.0)
        if not ptr.get("fresh"):
            return None
        snapped = ptr.get("snapped") or self.snap_pointer_to_control(
            float(ptr["nx"]), float(ptr["ny"]), workspace=workspace, source=str(ptr.get("source") or "gaze")
        )
        tx = int(snapped["cx"]) if snapped else int(ptr["x"])
        ty = int(snapped["cy"]) if snapped else int(ptr["y"])
        target_label = str(snapped.get("label") or "") if snapped else ""

        # "type <text> here/there"
        m_type = re.match(r"^(?:please\s+)?type\s+(.+?)\s+(?:here|there|in\s+(?:this|that))$", goal.strip(), re.I)
        if m_type:
            txt = m_type.group(1).strip().strip("\"'")
            return (
                {"action": "deictic_type", "x": tx, "y": ty, "text": txt, "target_text": target_label or None},
                {"pointer": ptr, "snapped": snapped},
            )
        # "scroll up/down here/there"
        m_scr = re.match(r"^(?:please\s+)?scroll\s+(up|down)(?:\s+(?:here|there|on\s+(?:this|that)))?$", low)
        if m_scr:
            ticks = 5 if m_scr.group(1) == "up" else -5
            return ({"action": "scroll", "x": tx, "y": ty, "ticks": ticks}, {"pointer": ptr, "snapped": snapped})
        # "drag this over there" / "drop here"
        if re.search(r"\b(drag|move|drop)\b", low) and self._drag_anchor is not None:
            ax, ay = self._drag_anchor
            return ({"action": "drag", "x1": ax, "y1": ay, "x2": tx, "y2": ty}, {"pointer": ptr, "snapped": snapped})
        # "right click that" / "double click that" / "click that" / "open this" / "select that"
        if re.search(r"\b(right[\s-]?click)\b", low):
            return ({"action": "right_click", "x": tx, "y": ty}, {"pointer": ptr, "snapped": snapped})
        if re.search(r"\b(double[\s-]?click)\b", low):
            return ({"action": "double_click", "x": tx, "y": ty}, {"pointer": ptr, "snapped": snapped})
        if re.search(r"\b(hold|long[\s-]?press)\b", low):
            return ({"action": "hold", "x": tx, "y": ty, "ms": 600}, {"pointer": ptr, "snapped": snapped})
        if re.search(r"\bmiddle[\s-]?click\b", low):
            return ({"action": "middle_click", "x": tx, "y": ty}, {"pointer": ptr, "snapped": snapped})
        if re.search(r"\b(click|press|tap|hit|open|select|toggle|push|put|focus)\b", low):
            step: dict[str, Any] = (
                {"action": "click", "target_text": target_label, "instruction": f"click {target_label}"}
                if target_label
                else {"action": "click", "x": tx, "y": ty}
            )
            return (step, {"pointer": ptr, "snapped": snapped})
        return None

    def prewarm(self, workspace: str = "ghost", window_title: str | None = None, pid: int | None = None) -> dict[str, Any]:
        """Speculatively refresh window list + AT-SPI salience digest while the user is still speaking."""
        t0 = time.perf_counter()
        ws = (workspace or "ghost").lower()
        wins = self.list_windows(ws)
        target_win = self.resolve_window(ws, window_title=window_title, pid=pid)
        digest = None
        if target_win is not None and self.atspi.available:
            _, nodes, _, _ = self.atspi.get_nodes(int(target_win["pid"]), force_refresh=True)
            pub = [{k: v for k, v in n.items() if k != "_act_ptr"} for n in nodes]
            if pub:
                digest = build_ui_salience_digest(pub)
        snap = {
            "ts": time.monotonic(),
            "workspace": ws,
            "windows": wins,
            "target_win": target_win,
            "digest": digest,
        }
        with self._prewarm_lock:
            self._prewarm_cache[ws] = snap
        return {
            "ok": True,
            "workspace": ws,
            "windows": len(wins),
            "salient_controls": len((digest or {}).get("salient_controls") or []),
            "prewarm_ms": round((time.perf_counter() - t0) * 1000.0, 2),
        }

    def _get_hot_digest(
        self,
        workspace: str,
        window_title: str | None = None,
        pid: int | None = None,
        max_age_s: float = 1.2,
    ) -> tuple[dict[str, Any] | None, dict[str, Any] | None, float, bool]:
        """Return (target_win, digest, observe_ms, prewarm_hit)."""
        t0 = time.perf_counter()
        if window_title is None and pid is None:
            with self._prewarm_lock:
                snap = self._prewarm_cache.get(workspace)
            if snap is not None and (time.monotonic() - float(snap.get("ts") or 0.0)) <= max_age_s:
                return snap.get("target_win"), snap.get("digest"), round((time.perf_counter() - t0) * 1000.0, 3), True
        target_win = self.resolve_window(workspace, window_title=window_title, pid=pid)
        digest = None
        if target_win is not None and self.atspi.available:
            _, nodes, _, _ = self.atspi.get_nodes(int(target_win["pid"]))
            pub = [{k: v for k, v in n.items() if k != "_act_ptr"} for n in nodes]
            if workspace == "desktop" and self.gnome_windows is not None:
                shift = screen_offset(self.atspi.window_frame.get(int(target_win["pid"])), target_win)
                for n in pub:
                    f = n.get("frame")
                    if isinstance(f, dict):
                        # A position we can't place on the screen is worse than none: it gets clicked.
                        n["frame"] = {**f, "x": f["x"] + shift[0], "y": f["y"] + shift[1]} if shift else None
            if pub:
                digest = build_ui_salience_digest(pub)
        return target_win, digest, round((time.perf_counter() - t0) * 1000.0, 3), False

    @staticmethod
    def _parse_direct_voice_step(goal: str) -> dict[str, Any] | None:
        """Zero-LLM parser for unambiguous non-control GUI actions (scroll/type/key/hotkey/focus/launch/close)."""
        s = re.sub(r"^\s*(?:please\s+)?(?:(?:ghost|gui|desktop)\s+)", "", goal.strip(), flags=re.I).strip()
        if not s:
            return None
        low = s.lower().rstrip(".!?")
        if low in ("scroll down", "page down"):
            return {"action": "scroll", "ticks": -5}
        if low in ("scroll up", "page up"):
            return {"action": "scroll", "ticks": 5}
        m_scr = re.match(r"^scroll\s+(up|down)(?:\s+(\d+))?$", low)
        if m_scr:
            amt = int(m_scr.group(2) or 4)
            return {"action": "scroll", "ticks": amt if m_scr.group(1) == "up" else -amt}
        m_type = re.match(r"^type\s+(.+)$", s, re.I)
        if m_type:
            txt = m_type.group(1).strip()
            if len(txt) >= 2 and txt[0] == txt[-1] and txt[0] in ("'", '"'):
                txt = txt[1:-1]
            return {"action": "type", "text": txt}
        m_hk = re.match(r"^(?:hotkey|shortcut)\s+(.+)$", s, re.I)
        if m_hk:
            raw = re.sub(r"\s+plus\s+", "+", m_hk.group(1).strip(), flags=re.I)
            keys = [k.strip() for k in re.split(r"[+\s]+", raw) if k.strip()]
            if keys:
                return {"action": "hotkey", "keys": keys}
        m_key = re.match(r"^(?:press|hit)\s+(enter|return|escape|esc|tab|space|backspace|up|down|left|right|home|end)$", low)
        if m_key:
            return {"action": "key", "key": m_key.group(1)}
        m_focus = re.match(r"^(?:focus|switch\s+to)\s+(.+)$", s, re.I)
        if m_focus:
            return {"action": "focus", "window_title": m_focus.group(1).strip().strip("\"'")}
        m_launch = re.match(r"^(?:launch|open\s+app)\s+(.+)$", s, re.I)
        if m_launch:
            return {"action": "launch", "command": m_launch.group(1).strip().strip("\"'")}
        m_open_app = re.match(r"^open\s+(terminal|calculator|files|browser)$", low)
        if m_open_app:
            cmd = {"terminal": "gnome-terminal", "calculator": "gnome-calculator",
                   "files": "nautilus", "browser": "firefox"}[m_open_app.group(1)]
            return {"action": "launch", "command": cmd}
        if low in ("close all apps", "close workspace", "quit all apps"):
            return {"action": "close", "all": True}
        return None

    def _act_intent_impl(
        self,
        goal: str,
        *,
        workspace: str = "ghost",
        window_title: str | None = None,
        pid: int | None = None,
        act_min_confidence: float = 0.70,
        verify: bool = True,
        allow_vision_fallback: bool = True,
        deadline_ms: float | None = None,
    ) -> dict[str, Any]:
        """Collapsed observe -> Tier 0 / Barbatos logprobs decide -> immediate execute in ONE call."""
        t0 = time.perf_counter()
        ws = (workspace or "ghost").lower()
        goal = goal.strip()
        if not goal:
            raise ValueError("act_intent requires a non-empty 'goal'")

        import ghosthand_decider as _decider

        # Risk gate applies even to direct/deictic commands.
        if _decider.RISKY.search(goal.lower()):
            return {
                "ok": True,
                "executed": False,
                "needs_confirmation": True,
                "reason": "risky goal",
                "workspace": ws,
                "goal": goal,
                "spoken": f"That sounds risky ({goal}). Say yes to confirm.",
                "elapsed_ms": round((time.perf_counter() - t0) * 1000.0, 2),
            }

        # One action must not claim a multi-step goal: "type hello, then click Save" would
        # type the whole sentence and report success. The reflex loop handles these.
        if _decider.is_compound_goal(goal):
            return {
                "ok": True,
                "executed": False,
                "needs_confirmation": False,
                "reason": "multi-step goal",
                "workspace": ws,
                "goal": goal,
                "elapsed_ms": round((time.perf_counter() - t0) * 1000.0, 2),
            }

        # Tier 0-Deictic: Eyes + Hand Pointing fusion ("click that", "type hello here", "scroll there") -> <1 ms!
        deictic = self._resolve_deictic_step(goal, ws)
        if deictic is not None:
            dstep, dmeta = deictic
            snapped = dmeta.get("snapped") or {}
            if snapped.get("label") and _decider.RISKY.search(str(snapped["label"]).lower()):
                return {
                    "ok": True,
                    "executed": False,
                    "needs_confirmation": True,
                    "reason": "risky snapped target",
                    "workspace": ws,
                    "goal": goal,
                    "snapped": snapped,
                    "spoken": f"You're pointing at {snapped['label']}. Say yes to confirm.",
                    "earcon": "ask",
                    "elapsed_ms": round((time.perf_counter() - t0) * 1000.0, 2),
                }
            if dstep.get("action") == "deictic_type":
                r_clk = self._exec_single_step({"action": "click", "x": dstep["x"], "y": dstep["y"]}, workspace=ws, default_title=window_title, default_pid=pid)
                r_typ = self._exec_single_step({"action": "type", "text": dstep["text"]}, workspace=ws, default_title=window_title, default_pid=pid)
                res = {"ok": bool(r_clk.get("ok") and r_typ.get("ok")), "click": r_clk, "type": r_typ, "strategy": "deictic_pointer_type"}
            else:
                res = self._exec_single_step(dstep, workspace=ws, default_title=window_title, default_pid=pid)
                res.pop("_elements", None)
                if dstep.get("x") is not None and dstep.get("y") is not None:
                    self._drag_anchor = (int(dstep["x"]), int(dstep["y"]))
                elif snapped.get("cx") is not None and snapped.get("cy") is not None:
                    self._drag_anchor = (int(snapped["cx"]), int(snapped["cy"]))
            return {
                "ok": bool(res.get("ok", True)),
                "executed": True,
                "needs_confirmation": False,
                "workspace": ws,
                "goal": goal,
                "decision": {
                    "chosen": "DEICTIC",
                    "confidence": float((dmeta.get("pointer") or {}).get("confidence") or 0.95),
                    "source": f"deictic_{(dmeta.get('pointer') or {}).get('source', 'pointer')}",
                    "decision_ms": 0.0,
                },
                "pointer": dmeta.get("pointer"),
                "snapped": snapped or None,
                "chosen_action": dstep,
                "execution": res,
                "earcon": "confirm" if res.get("ok", True) else "error",
                "elapsed_ms": round((time.perf_counter() - t0) * 1000.0, 2),
            }

        # Tier 0A: Direct non-control command (scroll/type/key/hotkey/focus/launch) -> <1 ms!
        direct_step = self._parse_direct_voice_step(goal)
        if direct_step is not None:
            res = self._exec_single_step(direct_step, workspace=ws, default_title=window_title, default_pid=pid)
            self._recent_context.append({"ts": time.time(), "goal": goal, "action": direct_step.get("action"), "res": res})
            self._recent_context = self._recent_context[-8:]
            return {
                "ok": bool(res.get("ok", True)),
                "executed": True,
                "needs_confirmation": False,
                "workspace": ws,
                "goal": goal,
                "decision": {"chosen": "DIRECT", "confidence": 0.99, "source": "tier0_command", "decision_ms": 0.0},
                "chosen_action": direct_step,
                "execution": res,
                "earcon": "confirm",
                "elapsed_ms": round((time.perf_counter() - t0) * 1000.0, 2),
            }

        # Observe (uses hot prewarmed digest when fresh -> ~0 ms!).
        target_win, digest, obs_ms, prewarm_hit = self._get_hot_digest(ws, window_title=window_title, pid=pid)
        options = _decider.options_from_digest(digest or {"salient_controls": []}, goal)

        # Short-circuit in <0.5ms when no real UI controls exist (only Z=wait) — avoids ~80ms empty logprobs round-trip!
        has_real_options = any(str((o.get("action") or {}).get("type") or "").lower() != "wait" for o in options)
        if not has_real_options and not allow_vision_fallback:
            return {
                "ok": True,
                "executed": False,
                "needs_confirmation": False,
                "reason": "no confident match",
                "workspace": ws,
                "goal": goal,
                "elapsed_ms": round((time.perf_counter() - t0) * 1000.0, 2),
            }

        # Tier 0B / Tier 1: direct label match (<0.2 ms) or a 1-token Barbatos pick (~20 ms).
        t_dec = time.perf_counter()
        decide_timeout_s = _decider.DEFAULT_TIMEOUT_S
        if deadline_ms is not None:
            decide_timeout_s = max(0.05, deadline_ms / 1000.0 - (t_dec - t0))
        decision = _decider.score_options(
            goal, options, act_min_confidence=act_min_confidence, timeout_s=decide_timeout_s
        )
        dec_ms = round((time.perf_counter() - t_dec) * 1000.0, 2)

        chosen = decision.get("chosen")
        chosen_action: dict[str, Any] | None = None
        if chosen is not None:
            for opt in options:
                if opt.get("label") == chosen:
                    chosen_action = opt.get("action")
                    break

        if chosen_action is None or str(chosen_action.get("type") or "").lower() == "wait":
            # Optional Tier 2 visual grounding fallback when no AT-SPI controls matched a direct click command.
            click_m = _decider._DIRECT_VERB_RE.match(goal)
            if allow_vision_fallback and click_m and self.vision.loaded:
                step = {"action": "click", "instruction": goal, "target_text": click_m.group("target").strip()}
                res = self._exec_single_step(step, workspace=ws, default_title=window_title, default_pid=pid)
                return {
                    "ok": bool(res.get("ok", True)),
                    "executed": True,
                    "needs_confirmation": False,
                    "workspace": ws,
                    "goal": goal,
                    "decision": {"chosen": "VISION", "confidence": 0.85, "source": "tier2_vision", "decision_ms": dec_ms},
                    "chosen_action": step,
                    "execution": res,
                    "earcon": "confirm",
                    "timings_ms": {"observation_ms": obs_ms, "decision_ms": dec_ms, "prewarm_hit": prewarm_hit},
                    "elapsed_ms": round((time.perf_counter() - t0) * 1000.0, 2),
                }
            return {
                "ok": True,
                "executed": False,
                "needs_confirmation": True,
                "reason": decision.get("reason") or "no confident match",
                "workspace": ws,
                "goal": goal,
                "decision": decision,
                "options": options,
                "earcon": "ask",
                "timings_ms": {"observation_ms": obs_ms, "decision_ms": dec_ms, "prewarm_hit": prewarm_hit},
                "elapsed_ms": round((time.perf_counter() - t0) * 1000.0, 2),
            }

        # The caller has stopped waiting and moved on; acting now would act twice.
        if deadline_ms is not None and (time.perf_counter() - t0) * 1000.0 > deadline_ms:
            return {
                "ok": True,
                "executed": False,
                "needs_confirmation": False,
                "reason": "deadline passed",
                "workspace": ws,
                "goal": goal,
                "elapsed_ms": round((time.perf_counter() - t0) * 1000.0, 2),
            }

        # Execute chosen action immediately in-process!
        target_label = str(chosen_action.get("target") or "")
        step: dict[str, Any] = {
            "action": str(chosen_action.get("type") or "click"),
            "instruction": f"click {target_label}" if target_label else goal,
            "target_text": target_label or None,
        }
        before_bgr: np.ndarray | None = None
        if verify:
            try:
                before_bgr, _ = self._grab_bgr(ws)
            except Exception:
                before_bgr = None

        exec_pid = pid if pid is not None else (int(target_win["pid"]) if target_win and target_win.get("pid") else None)
        res = self._exec_single_step(step, workspace=ws, default_title=window_title, default_pid=exec_pid)
        res.pop("_elements", None)

        vdiff = None
        settle_ms = 0.0
        if verify and before_bgr is not None:
            try:
                _, vdiff, settle_ms = wait_until_settled(
                    lambda: self._grab_bgr(ws)[0],
                    before_bgr,
                    max_wait_ms=80.0,
                    poll_ms=4.0,
                    quiet_frames_needed=2,
                )
            except Exception:
                vdiff = None

        # Invalidate prewarm cache since we just mutated the UI.
        with self._prewarm_lock:
            self._prewarm_cache.pop(ws, None)
        self._recent_context.append({"ts": time.time(), "goal": goal, "target": target_label, "strategy": res.get("strategy")})
        self._recent_context = self._recent_context[-8:]

        return {
            "ok": bool(res.get("ok", True)),
            "executed": True,
            "needs_confirmation": False,
            "workspace": ws,
            "goal": goal,
            "decision": decision,
            "chosen_action": chosen_action,
            "execution": res,
            "visual_diff": vdiff,
            "earcon": "confirm" if res.get("ok", True) else "error",
            "timings_ms": {
                "observation_ms": obs_ms,
                "decision_ms": dec_ms,
                "dispatch_ms": float(res.get("dispatch_ms") or 0.0),
                "settle_ms": round(settle_ms, 2),
                "prewarm_hit": prewarm_hit,
            },
            "elapsed_ms": round((time.perf_counter() - t0) * 1000.0, 2),
        }

    def act_intent(
        self,
        goal: str,
        *,
        workspace: str = "ghost",
        window_title: str | None = None,
        pid: int | None = None,
        act_min_confidence: float = 0.70,
        verify: bool = True,
        allow_vision_fallback: bool = True,
        state_id: str | None = None,
        max_visual_drift: float = 0.06,
        idempotency_key: str | None = None,
        deadline_ms: float | None = None,
    ) -> dict[str, Any]:
        """Guarded entry point: optional state_id admission gate + idempotency.

        Mirrors cua_do: a stale/expired state_id rejects before any input is
        sent; an idempotency_key replays the stored result instead of
        re-executing. On execution, mints a fresh `next_state_id` from the
        post-action frame. Non-executed outcomes (ask / risky / no match)
        abort the reservation so a retry re-decides.
        """
        ws = (workspace or "ghost").lower()
        idem_hash: str | None = None
        if idempotency_key is not None and str(idempotency_key).strip():
            idem_hash = canonical_request_hash(
                {
                    "goal": goal,
                    "workspace": ws,
                    "window_title": window_title,
                    "pid": pid,
                    "act_min_confidence": act_min_confidence,
                    "verify": verify,
                    "allow_vision_fallback": allow_vision_fallback,
                }
            )
            mode, res = self.idempotency.begin(str(idempotency_key), idem_hash)
            if mode == "replay" and isinstance(res, dict):
                replayed = dict(res)
                replayed["idempotency_replayed"] = True
                return replayed
            if mode in ("conflict", "in_progress", "invalid") and isinstance(res, dict):
                return res

        if state_id is not None and str(state_id).strip():
            try:
                before_bgr, _ = self._grab_bgr(ws)
            except Exception:
                before_bgr = None
            guard = self.state_store.verify(
                str(state_id),
                workspace=ws,
                current_windows=self.list_windows(ws),
                current_bgr=before_bgr,
                max_visual_drift=max_visual_drift,
            )
            if not guard.get("ok"):
                if idem_hash is not None:
                    self.idempotency.abort(str(idempotency_key), idem_hash)
                return {"ok": False, "executed": False, "workspace": ws, "goal": goal, **guard}

        try:
            payload = self._act_intent_impl(
                goal,
                workspace=workspace,
                window_title=window_title,
                pid=pid,
                act_min_confidence=act_min_confidence,
                verify=verify,
                allow_vision_fallback=allow_vision_fallback,
                deadline_ms=deadline_ms,
            )
        except Exception:
            if idem_hash is not None:
                self.idempotency.abort(str(idempotency_key), idem_hash)
            raise

        if payload.get("executed"):
            try:
                after_bgr, _ = self._grab_bgr(ws)
            except Exception:
                after_bgr = None
            payload["next_state_id"] = self.state_store.mint(
                workspace=ws, windows=self.list_windows(ws), bgr=after_bgr
            )

        if idem_hash is not None:
            if payload.get("executed"):
                self.idempotency.complete(str(idempotency_key), idem_hash, payload)
            else:
                self.idempotency.abort(str(idempotency_key), idem_hash)
        return payload

    # --- Unified 5-Tool MCP Surface ---

    def mcp_tools_list(self) -> list[dict[str, Any]]:
        return [
            {
                "name": "cua_status",
                "description": "Unified Ghosthand status: in-process Dexter-1-0.8B CUDA Graph, MIT-SHM, GPU NCC cache, direct C libatspi2, direct XTest, and open windows on :99 (ghost) and :0 (desktop).",
                "inputSchema": {"type": "object", "properties": {}, "additionalProperties": False},
                "annotations": {"readOnlyHint": True},
            },
            {
                "name": "cua_observe",
                "description": "Observe the current desktop/workspace state in ~3 ms: open windows, compact salience UI digest (AT-SPI controls), and optional SIMD TurboJPEG screenshot.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "workspace": {"type": "string", "enum": ["ghost", "desktop"], "description": "'ghost' (default, isolated :99) or 'desktop' (:0)."},
                        "window_title": {"type": "string", "description": "Optional window title filter for AT-SPI salience digest."},
                        "pid": {"type": "integer", "description": "Optional PID filter."},
                        "include_image": {"type": "boolean", "description": "Attach fast JPEG screenshot (default true)."},
                    },
                    "additionalProperties": False,
                },
                "annotations": {"readOnlyHint": True},
            },
            {
                "name": "cua_do",
                "description": (
                    "Unified Ghosthand executor: perform a single GUI action OR a batched multi-step workflow (`steps: [...]`) "
                    "in ONE call with zero focus stealing on workspace='ghost' (:99, default; live viewer http://127.0.0.1:8767/). "
                    "Supports actions: launch, close, focus, click, double_click, right_click, middle_click, move (hover), hold (long-press), drag, scroll, type, key, hotkey, sleep. "
                    "Uses direct C libatspi2 (~0.1 ms), GPU CUDA NCC cache (~0.4 ms), zero-JPEG in-process Dexter CUDA Graph (~30 ms), "
                    "and direct libXtst typing (~0.4 ms). Returns visual_diff + exact change_bbox + ui_digest. "
                    "On workspace='desktop' the user shares the screen, so type, key and hotkey need window_title or pid; "
                    "they stop if another window comes to the front."
                ),
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "workspace": {"type": "string", "enum": ["ghost", "desktop"], "description": "'ghost' (default, isolated :99) or 'desktop' (:0)."},
                        "window_title": {"type": "string", "description": "Target window title substring. type, key and hotkey on 'desktop' need this or pid."},
                        "pid": {"type": "integer", "description": "Default target PID."},
                        "action": {"type": "string", "enum": ["launch", "close", "focus", "click", "double_click", "right_click", "middle_click", "move", "hold", "drag", "scroll", "type", "key", "hotkey", "sleep"]},
                        "button": {"type": "string", "enum": ["left", "right", "middle"], "description": "Mouse button for hold/middle_click steps (default left)."},
                        "instruction": {"type": "string", "description": "Target description for single click/act."},
                        "target_text": {"type": "string", "description": "Exact button/control label hint."},
                        "command": {"type": "string", "description": "App/command for action='launch'."},
                        "args": {"type": "array", "items": {"type": "string"}},
                        "text": {"type": "string", "description": "Text for action='type'."},
                        "key": {"type": "string", "description": "Key name for action='key' (e.g. Return, Escape, Tab)."},
                        "modifiers": {"type": "array", "items": {"type": "string"}},
                        "keys": {"type": "array", "items": {"type": "string"}, "description": "Chord for action='hotkey'."},
                        "x": {"type": "integer"}, "y": {"type": "integer"},
                        "x1": {"type": "integer"}, "y1": {"type": "integer"},
                        "x2": {"type": "integer"}, "y2": {"type": "integer"},
                        "ticks": {"type": "integer"}, "ms": {"type": "integer"}, "all": {"type": "boolean"},
                        "strategy": {"type": "string", "enum": ["auto", "ax", "dexter"]},
                        "steps": {
                            "type": "array",
                            "description": "Ordered batch of up to 30 action objects (same fields as single action).",
                            "items": {"type": "object"},
                        },
                        "verify": {"type": "boolean", "description": "Compute vectorized before/after visual_diff + change_bbox (default true)."},
                        "return_image": {"type": "boolean", "description": "Attach post-action JPEG screenshot (default false for speed; set true when you need to read pixels)."},
                        "state_id": {"type": "string", "description": "Optional NOCA-style state_id from cua_observe/cua_do; rejects stale or expired screen/window state before dispatching input."},
                        "max_visual_drift": {"type": "number", "description": "Optional visual drift threshold (0..1, default 0.06) when validating state_id."},
                        "idempotency_key": {"type": "string", "description": "Optional mutation idempotency key (1..128 chars); replays completed result on retry instead of double-clicking."},
                    },
                    "additionalProperties": False,
                },
                "annotations": {"readOnlyHint": False},
            },
        {
            "name": "cua_decide",
            "description": (
                "Fast action decider: observe the workspace (~3 ms AT-SPI salience digest), build labeled action options from the "
                "visible controls, and score them via Tier 0 direct match (<0.2 ms) or ONE Barbatos forward pass (~25 ms). "
                "Returns the chosen option (or 'ask' when below the confidence gate / risky goal)."
            ),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "goal": {"type": "string", "description": "What the agent is trying to accomplish next."},
                    "workspace": {"type": "string", "enum": ["ghost", "desktop"], "description": "'ghost' (default, isolated :99) or 'desktop' (:0)."},
                    "window_title": {"type": "string", "description": "Optional window title filter for the AT-SPI digest."},
                    "pid": {"type": "integer", "description": "Optional PID filter."},
                    "act_min_confidence": {"type": "number", "description": "Confidence gate threshold (default 0.70). Below it, returns ask."},
                },
                "additionalProperties": False,
            },
            "annotations": {"readOnlyHint": True},
        },
        {
            "name": "cua_act_intent",
            "description": (
                "Single-hop observe + decide + execute for voice/fast GUI control. Runs Tier 0 direct match (<1 ms) or "
                "one Barbatos logprob forward pass (~25 ms), re-verifies target presence, and executes immediately in-process "
                "if confident and non-risky."
            ),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "goal": {"type": "string", "description": "Natural-language GUI intent (e.g. 'click OK', 'scroll down', 'focus terminal')."},
                    "workspace": {"type": "string", "enum": ["ghost", "desktop"]},
                    "window_title": {"type": "string"},
                    "pid": {"type": "integer"},
                    "act_min_confidence": {"type": "number"},
                    "verify": {"type": "boolean"},
                    "state_id": {"type": "string", "description": "Optional NOCA-style state_id from cua_observe/cua_do; rejects stale or expired screen/window state before dispatching input."},
                    "max_visual_drift": {"type": "number", "description": "Optional visual drift threshold (0..1, default 0.06) when validating state_id."},
                    "idempotency_key": {"type": "string", "description": "Optional mutation idempotency key (1..128 chars); replays completed result on retry instead of double-clicking."},
                },
                "required": ["goal"],
                "additionalProperties": False,
            },
            "annotations": {"readOnlyHint": False},
        },
        {
            "name": "cua_sight_region",
            "description": (
                "Foveated read-only inspection around the user's live eye-gaze / fingertip pointer: returns a "
                "sharp 960x640 crop centered on where the user is looking (with a cyan reticle at the exact gaze point), "
                "plus snapped control, active window, and nearby AT-SPI labels/text."
            ),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "workspace": {"type": "string", "enum": ["ghost", "desktop"]},
                    "x": {"type": "integer"},
                    "y": {"type": "integer"},
                    "radius": {"type": "integer"},
                    "include_image": {"type": "boolean"},
                },
                "additionalProperties": False,
            },
            "annotations": {"readOnlyHint": True},
        },
    ]

    def mcp_call_tool(self, name: str, args: dict[str, Any]) -> dict[str, Any]:
        t0 = time.perf_counter()
        if name == "cua_status":
            data = {
                "status": "ok",
                "architecture": "unified-single-daemon",
                "version": SERVER_VERSION,
                "viewer_url": f"http://{DEFAULT_HOST}:{DEFAULT_PORT}/",
                "mcp_url": f"http://{DEFAULT_HOST}:{DEFAULT_PORT}/mcp",
                "gpu_vla": {"loaded": self.vision.loaded, "model": self.vision.model_name, "transport": "zero-jpeg-shm-cuda-dma"},
                "engines": {
                    "mit_shm": self.ghost_shm is not None,
                    "turbojpeg_simd": _TURBOJPEG.available,
                    "gpu_cuda_ncc": True,
                    "direct_c_atspi": self.atspi.available,
                    "direct_xtest_mouse_keyboard": True,
                    "fast_x11_window_index": True,
                    "noca_state_guard": True,
                    "noca_idempotency_guard": True,
                },
                "guards": {
                    "state_store": self.state_store.stats(),
                    "idempotency": self.idempotency.stats(),
                },
                "ghost_windows": self.list_windows("ghost"),
                "desktop_windows": self.list_windows("desktop"),
            }
            return {
                "content": [{"type": "text", "text": json.dumps(data, indent=2)}],
                "_meta": {"cua_timings": {"observation_ms": round((time.perf_counter() - t0) * 1000.0, 3)}},
            }

        if name == "cua_observe":
            ws = str(args.get("workspace") or "ghost").lower()
            include_img = bool(args.get("include_image", True))
            wins = self.list_windows(ws)
            target_win = self.resolve_window(ws, window_title=args.get("window_title"), pid=args.get("pid"))
            ptr = self.get_pointer(max_age_s=5.0)
            digest = None
            if target_win is not None and self.atspi.available:
                _, nodes, _, _ = self.atspi.get_nodes(int(target_win["pid"]))
                pub = [{k: v for k, v in n.items() if k != "_act_ptr"} for n in nodes]
                if pub:
                    digest = build_ui_salience_digest(pub)
            jpg: bytes | None = None
            foveated_jpg: bytes | None = None
            foveated_roi: list[int] | None = None
            cap_ms = 0.0
            dw, dh = self._workspace_size(ws)
            obs_bgr: np.ndarray | None = None
            if include_img:
                bgr, cap_ms = self._grab_bgr(ws)
                obs_bgr = bgr
                dh, dw = int(bgr.shape[0]), int(bgr.shape[1])
                jpg = _encode_model_jpeg(bgr, max_side=MODEL_IMAGE_MAX_SIDE, quality=JPEG_QUALITY)
                # On ultrawide desktop, ALSO attach a sharp foveated crop centered on the user's gaze/cursor
                # so small text at the user's attention point is 100% readable!
                if ws == "desktop" and (float(dw) / float(max(1, dh))) > 2.2:
                    fx, fy, pointing = self._attention_point(ptr, target_win, dw, dh)
                    z_roi = compute_foveated_roi(dw, dh, focus_x=fx, focus_y=fy, zoom=True)
                    if z_roi is not None:
                        rx0, ry0, rw, rh = z_roi
                        crop = bgr[ry0 : ry0 + rh, rx0 : rx0 + rw]
                        if pointing:  # never mark a spot nobody is pointing at
                            crop = draw_gaze_reticle_bgr(crop, fx - rx0, fy - ry0)
                        foveated_jpg = _encode_model_jpeg(crop, max_side=960, quality=84)
                        foveated_roi = [rx0, ry0, rw, rh]
            state_id = self.state_store.mint(
                workspace=ws,
                windows=wins,
                bgr=obs_bgr,
                target_win=target_win,
            )
            payload = {
                "workspace": ws,
                "state_id": state_id,
                "state_ttl_s": 30,
                "display_w": dw,
                "display_h": dh,
                "capture_backend": getattr(self, "last_desktop_backend", "x11") if ws == "desktop" else "mit_shm",
                "viewer_url": f"http://{DEFAULT_HOST}:{DEFAULT_PORT}/",
                "capture_ms": round(cap_ms, 2),
                "pointer": ptr,
                "foveated_gaze_roi": foveated_roi,
                "windows": wins,
                "ui_digest": digest,
            }
            blocks: list[dict[str, Any]] = [{"type": "text", "text": json.dumps(payload, indent=2)}]
            if jpg is not None:
                blocks.append({"type": "image", "data": base64.b64encode(jpg).decode("ascii"), "mimeType": "image/jpeg"})
            if foveated_jpg is not None:
                blocks.append({"type": "image", "data": base64.b64encode(foveated_jpg).decode("ascii"), "mimeType": "image/jpeg"})
            return {
                "content": blocks,
                "_meta": {"cua_timings": {"observation_ms": round((time.perf_counter() - t0) * 1000.0, 3)}},
            }

        if name == "cua_do":
            ws = str(args.get("workspace") or "ghost").lower()
            default_title = args.get("window_title")
            default_pid = args.get("pid")
            default_mode = str(args.get("mode") or ("background" if ws == "ghost" else "drive")).lower()
            verify = bool(args.get("verify", True))
            return_image = bool(args.get("return_image", False))
            state_id_req = args.get("state_id")
            max_visual_drift = float(args.get("max_visual_drift", 0.06))
            idem_key = args.get("idempotency_key")
            idem_hash: str | None = None

            if idem_key is not None and str(idem_key).strip():
                # state_id / max_visual_drift are admission guards, not part of
                # the mutation identity: re-observing between retries must
                # still replay instead of conflicting on a fresh state_id.
                idem_hash = canonical_request_hash(
                    {k: v for k, v in args.items() if k not in ("state_id", "max_visual_drift")}
                )
                idem_mode, idem_res = self.idempotency.begin(str(idem_key), idem_hash)
                if idem_mode == "replay" and isinstance(idem_res, dict):
                    replayed = dict(idem_res)
                    replayed["idempotency_replayed"] = True
                    return {
                        "content": [{"type": "text", "text": json.dumps(replayed, indent=2)}],
                        "_meta": {"cua_timings": {"idempotency_replay_ms": round((time.perf_counter() - t0) * 1000.0, 3)}},
                    }
                if idem_mode in ("conflict", "in_progress", "invalid") and isinstance(idem_res, dict):
                    return {
                        "content": [{"type": "text", "text": json.dumps(idem_res, indent=2)}],
                        "_meta": {"cua_timings": {"guard_ms": round((time.perf_counter() - t0) * 1000.0, 3)}},
                    }

            try:
                steps = args.get("steps")
                if isinstance(steps, list) and steps:
                    step_list = steps[:30]
                else:
                    step_list = [args]

                before_bgr: np.ndarray | None = None
                if verify or state_id_req:
                    try:
                        before_bgr, _ = self._grab_bgr(ws)
                    except Exception:
                        before_bgr = None

                state_guard: dict[str, Any] | None = None
                if state_id_req is not None and str(state_id_req).strip():
                    cur_wins = self.list_windows(ws)
                    state_guard = self.state_store.verify(
                        str(state_id_req),
                        workspace=ws,
                        current_windows=cur_wins,
                        current_bgr=before_bgr,
                        max_visual_drift=max_visual_drift,
                    )
                    if not state_guard.get("ok"):
                        if idem_key is not None and idem_hash is not None:
                            self.idempotency.abort(str(idem_key), idem_hash)
                        reject_payload = {
                            "ok": False,
                            "workspace": ws,
                            "steps_executed": 0,
                            "steps_succeeded": 0,
                            "steps_failed": 0,
                            "elapsed_ms": round((time.perf_counter() - t0) * 1000.0, 2),
                            **state_guard,
                        }
                        return {
                            "content": [{"type": "text", "text": json.dumps(reject_payload, indent=2)}],
                            "_meta": {"cua_timings": {"state_guard_ms": round((time.perf_counter() - t0) * 1000.0, 3)}},
                        }

                obs_ms = 0.0
                inf_ms = 0.0
                disp_ms = 0.0
                results: list[dict[str, Any]] = []
                failed = 0
                stopped = False
                last_elements: list[dict[str, Any]] | None = None
                for idx, st in enumerate(step_list, 1):
                    try:
                        r = self._exec_single_step(
                            st,
                            workspace=ws,
                            default_title=default_title,
                            default_pid=default_pid,
                            mode=default_mode,
                        )
                        obs_ms += float(r.get("observation_ms") or 0.0)
                        inf_ms += float(r.get("inference_ms") or 0.0)
                        disp_ms += float(r.get("dispatch_ms") or 0.0)
                        if "_elements" in r:
                            last_elements = r.pop("_elements")
                        # Propagate newly launched PID to subsequent steps in the same batch!
                        if r.get("action") == "launch" and r.get("pid") and default_pid is None:
                            default_pid = int(r["pid"])
                        results.append({"step": idx, **r})
                    except Exception as err:
                        failed += 1
                        stopped = isinstance(err, InputStopped)
                        results.append({"step": idx, "action": st.get("action"), "ok": False, "error": str(err)})
                        break

                vdiff = None
                post_jpg: bytes | None = None
                after_bgr: np.ndarray | None = None
                fb_ms = 0.0
                if verify or return_image:
                    t_fb = time.perf_counter()
                    did_input = any(r.get("action") in ("click", "double_click", "right_click", "type", "key", "hotkey") for r in results)
                    if verify and did_input and before_bgr is not None:
                        # Optimal-stopping settle detector (exits in ~4-15 ms instead of fixed 25 ms sleep!)
                        after_bgr, vdiff, _ = wait_until_settled(
                            lambda: self._grab_bgr(ws)[0],
                            before_bgr,
                            max_wait_ms=80.0,
                            poll_ms=4.0,
                            quiet_frames_needed=2,
                        )
                    else:
                        after_bgr, _ = self._grab_bgr(ws)
                        if verify and before_bgr is not None and before_bgr.shape == after_bgr.shape:
                            vdiff = fast_visual_diff(before_bgr, after_bgr)
                    if return_image:
                        post_jpg = _encode_model_jpeg(after_bgr, max_side=MODEL_IMAGE_MAX_SIDE, quality=JPEG_QUALITY)
                    fb_ms = (time.perf_counter() - t_fb) * 1000.0

                next_state_id = self.state_store.mint(
                    workspace=ws,
                    windows=self.list_windows(ws),
                    bgr=after_bgr,
                )
                digest = (
                    build_ui_salience_digest(last_elements, change_bbox=(vdiff or {}).get("change_bbox"))
                    if last_elements
                    else None
                )
                payload = {
                    "ok": failed == 0,
                    "workspace": ws,
                    "next_state_id": next_state_id,
                    "state_guard": state_guard,
                    "viewer_url": f"http://{DEFAULT_HOST}:{DEFAULT_PORT}/",
                    "steps_executed": len(results),
                    "steps_succeeded": sum(1 for r in results if r.get("ok")),
                    "steps_failed": failed,
                    **({"stopped": True} if stopped else {}),
                    "elapsed_ms": round((time.perf_counter() - t0) * 1000.0, 2),
                    "results": results,
                    "visual_diff": vdiff,
                    "ui_digest": digest,
                    "timings": {
                        "observation_ms": round(obs_ms, 3),
                        "inference_ms": round(inf_ms, 3),
                        "dispatch_ms": round(disp_ms, 3),
                        "feedback_ms": round(fb_ms, 3),
                    },
                }
                if idem_key is not None and idem_hash is not None:
                    self.idempotency.complete(str(idem_key), idem_hash, payload)
                blocks = [{"type": "text", "text": json.dumps(payload, indent=2)}]
                if post_jpg is not None:
                    blocks.append({"type": "image", "data": base64.b64encode(post_jpg).decode("ascii"), "mimeType": "image/jpeg"})
                return {"content": blocks, "_meta": {"cua_timings": payload["timings"]}}
            except Exception:
                if idem_key is not None and idem_hash is not None:
                    self.idempotency.abort(str(idem_key), idem_hash)
                raise

        if name == "cua_decide":
            goal = str(args.get("goal") or "").strip()
            if not goal:
                raise ValueError("cua_decide requires a non-empty 'goal'")
            ws = str(args.get("workspace") or "ghost")
            window_title = args.get("window_title")
            pid_filter = args.get("pid")
            act_min_confidence = float(args.get("act_min_confidence") or 0.70)

            # Observe: reuse the same AT-SPI salience digest path as cua_observe.
            t_obs = time.perf_counter()
            target_win = self.resolve_window(ws, window_title=window_title, pid=pid_filter)
            digest = None
            if target_win is not None and self.atspi.available:
                _, nodes, _, _ = self.atspi.get_nodes(int(target_win["pid"]))
                pub = [{k: v for k, v in n.items() if k != "_act_ptr"} for n in nodes]
                if pub:
                    digest = build_ui_salience_digest(pub)
            obs_ms = (time.perf_counter() - t_obs) * 1000.0
            salient = (digest or {}).get("salient_controls") or []

            # Build labeled action options from the visible controls.
            import ghosthand_decider as _decider
            options = _decider.options_from_digest(digest or {"salient_controls": []}, goal)
            t_dec = time.perf_counter()
            decision = _decider.score_options(goal, options, act_min_confidence=act_min_confidence)
            dec_ms = (time.perf_counter() - t_dec) * 1000.0

            chosen = decision.get("chosen")
            chosen_action = None
            if chosen is not None:
                for opt in options:
                    if opt.get("label") == chosen:
                        chosen_action = opt.get("action")
                        break

            payload = {
                "ok": True,
                "workspace": ws,
                "goal": goal,
                "decision": decision,
                "chosen_action": chosen_action,
                "options": options,
                "salient_controls": salient,
                "timings_ms": {"observation_ms": round(obs_ms, 3), "decision_ms": round(dec_ms, 3)},
            }
            return {"content": [{"type": "text", "text": json.dumps(payload, indent=2)}], "_meta": {"cua_timings": payload["timings_ms"]}}

        if name == "cua_act_intent":
            payload = self.act_intent(
                str(args.get("goal") or ""),
                workspace=str(args.get("workspace") or "ghost"),
                window_title=args.get("window_title"),
                pid=args.get("pid"),
                act_min_confidence=float(args.get("act_min_confidence") or 0.70),
                verify=bool(args.get("verify", True)),
                state_id=args.get("state_id"),
                max_visual_drift=float(args.get("max_visual_drift", 0.06)),
                idempotency_key=args.get("idempotency_key"),
            )
            return {
                "content": [{"type": "text", "text": json.dumps(payload, indent=2)}],
                "_meta": {"cua_timings": payload.get("timings_ms") or {}},
            }

        if name == "cua_sight_region":
            payload = self.sight_read_region(
                x=args.get("x"),
                y=args.get("y"),
                radius=int(args.get("radius") or 320),
                workspace=str(args.get("workspace") or "desktop"),
                include_image=bool(args.get("include_image", True)),
            )
            img_b64 = payload.pop("image_b64", None)
            blocks: list[dict[str, Any]] = [{"type": "text", "text": json.dumps(payload, indent=2)}]
            if img_b64:
                blocks.append({"type": "image", "data": img_b64, "mimeType": "image/jpeg"})
            return {
                "content": blocks,
                "_meta": {"cua_timings": {"observation_ms": payload.get("read_ms", 0.0)}},
            }

        raise ValueError(f"Unknown tool: {name!r}")


# ---------------------------------------------------------------------------
# 5. Single HTTP Server: Streamable HTTP MCP (/mcp) + Live Viewer (/, /stream.mjpg)
# ---------------------------------------------------------------------------

VIEWER_HTML = """<!doctype html>
<html lang="en"><head><meta charset="utf-8"><title>Ghosthand Unified Reflex Engine (:99)</title>
<style>
  body { margin:0; background:#0b0e14; color:#e6edf3; font-family:ui-monospace,monospace; display:flex; flex-direction:column; height:100vh; }
  header { padding:8px 14px; background:#141a24; border-bottom:1px solid #253045; display:flex; align-items:center; justify-content:space-between; gap:10px; font-size:12px; flex-wrap:wrap; }
  .row { display:flex; align-items:center; gap:8px; flex-wrap:wrap; }
  .pill { background:#102a1d; color:#4ade80; border:1px solid #1e4d35; padding:3px 9px; border-radius:999px; font-weight:600; }
  .pill-sight { background:#0c2233; color:#38bdf8; border:1px solid #1e4d6b; padding:3px 9px; border-radius:999px; font-weight:600; }
  .btn { background:#1d2738; color:#e6edf3; border:1px solid #334155; padding:4px 10px; border-radius:6px; font:inherit; cursor:pointer; }
  .btn:hover { background:#27354c; border-color:#475569; }
  .btn.active { background:#0c2b44; color:#38bdf8; border-color:#38bdf8; }
  main { flex:1; display:flex; align-items:center; justify-content:center; overflow:hidden; background:#07090d; position:relative; }
  .stage { position:relative; max-width:100%; max-height:100%; display:inline-block; }
  img { max-width:100vw; max-height:calc(100vh - 50px); object-fit:contain; box-shadow:0 12px 48px rgba(0,0,0,.6); display:block; }
  canvas#hud { position:absolute; inset:0; width:100%; height:100%; pointer-events:none; }
  .empty-card { position:absolute; top:50%; left:50%; transform:translate(-50%,-50%); background:rgba(15,23,36,0.92); border:1px solid #2a3a52; border-radius:12px; padding:20px 24px; text-align:center; max-width:480px; box-shadow:0 16px 48px rgba(0,0,0,0.65); }
  .empty-card h3 { margin:0 0 8px 0; font-size:15px; color:#f1f5f9; }
  .empty-card p { margin:0 0 14px 0; font-size:12px; color:#94a3b8; line-height:1.5; }
  .empty-card .actions { display:flex; gap:8px; justify-content:center; flex-wrap:wrap; }
  .hidden { display:none !important; }
</style></head><body>
<header>
  <div class="row">
    <span class="pill">GHOSTHAND UNIFIED :99 &middot; __HOST__</span>
    <span id="sight-pill" class="pill-sight">SIGHT: idle</span>
    <button id="tab-ghost" class="btn active" onclick="setView('ghost')">Ghost Desktop (:99)</button>
    <button id="tab-cams" class="btn" onclick="setView('cams')">Dual Sight Cameras</button>
    <span id="meta" style="color:#94a3b8;">Zero-Copy SHM + In-Process Dexter CUDA Graph</span>
  </div>
  <div class="row">
    <button class="btn" onclick="launchApp('alacritty')">+ Terminal</button>
    <button class="btn" onclick="launchApp('firefox')">+ Firefox</button>
    <span id="wins" style="color:#94a3b8;">Loading...</span>
  </div>
</header>
<main>
  <div class="stage" id="stage-ghost">
    <img id="feed" src="/stream.mjpg" alt="Ghosthand Live">
    <canvas id="hud"></canvas>
    <div id="empty-card" class="empty-card hidden">
      <h3>Ghosthand Isolated Desktop (:99) is Ready</h3>
      <p>No apps are open in the isolated <code>:99</code> workspace yet (your full-screen Sight eye/hand pointer runs directly on your main monitor). Launch a test app here or inspect your live cameras:</p>
      <div class="actions">
        <button class="btn" onclick="launchApp('alacritty')">Open Terminal (:99)</button>
        <button class="btn" onclick="launchApp('firefox')">Open Firefox (:99)</button>
        <button class="btn" onclick="setView('cams')">View Dual Cameras</button>
      </div>
    </div>
  </div>
  <div class="stage hidden" id="stage-cams">
    <img id="cam-feed" alt="Dual Sight Cameras (BRIO + C920)" style="min-width:640px; min-height:180px; border:1px solid #253045; border-radius:8px;">
  </div>
</main>
<script>
let screenW = 1920, screenH = 1080, activeView = 'ghost', camTimer = null;
const hud = document.getElementById('hud');
const ctx = hud.getContext('2d');
const feed = document.getElementById('feed');
const camFeed = document.getElementById('cam-feed');
function setView(v) {
  activeView = v;
  document.getElementById('tab-ghost').classList.toggle('active', v === 'ghost');
  document.getElementById('tab-cams').classList.toggle('active', v === 'cams');
  document.getElementById('stage-ghost').classList.toggle('hidden', v !== 'ghost');
  document.getElementById('stage-cams').classList.toggle('hidden', v !== 'cams');
  if (camTimer) { clearInterval(camTimer); camTimer = null; }
  if (v === 'cams') {
    const refresh = () => { camFeed.src = 'http://127.0.0.1:8769/preview.jpg?t=' + Date.now(); };
    refresh();
    camTimer = setInterval(refresh, 100);
  }
}
async function launchApp(command) {
  try {
    document.getElementById('wins').textContent = 'Launching ' + command + '...';
    await fetch('/launch', { method:'POST', headers:{'Content-Type':'application/json'}, body:JSON.stringify({command}) });
    setView('ghost');
  } catch (e) { console.error(e); }
}
function drawHud(p) {
  const rect = feed.getBoundingClientRect();
  if (!rect.width || !rect.height) return;
  if (hud.width !== Math.round(rect.width) || hud.height !== Math.round(rect.height)) {
    hud.width = Math.round(rect.width); hud.height = Math.round(rect.height);
  }
  ctx.clearRect(0, 0, hud.width, hud.height);
  if (!p || !p.fresh) return;
  const sx = hud.width / screenW, sy = hud.height / screenH;
  if (p.snapped && p.snapped.frame) {
    const f = p.snapped.frame;
    ctx.strokeStyle = '#4ade80'; ctx.lineWidth = 2.5;
    ctx.fillStyle = 'rgba(74,222,128,0.14)';
    ctx.fillRect(f.x * sx, f.y * sy, f.w * sx, f.h * sy);
    ctx.strokeRect(f.x * sx, f.y * sy, f.w * sx, f.h * sy);
    ctx.fillStyle = '#4ade80'; ctx.font = 'bold 12px ui-monospace,monospace';
    ctx.fillText(`SNAP: ${p.snapped.label || p.snapped.role}`, f.x * sx + 4, Math.max(14, f.y * sy - 5));
  }
  const px = p.nx * hud.width, py = p.ny * hud.height;
  const color = p.source === 'hand' ? '#fbbf24' : (p.source === 'fused' ? '#c084fc' : '#38bdf8');
  ctx.beginPath(); ctx.arc(px, py, p.gesture === 'pinch_click' ? 18 : 11, 0, Math.PI * 2);
  ctx.strokeStyle = color; ctx.lineWidth = 2.5; ctx.stroke();
  ctx.beginPath(); ctx.arc(px, py, 3, 0, Math.PI * 2); ctx.fillStyle = color; ctx.fill();
}
setInterval(async () => {
  try {
    const h = await (await fetch('/health')).json();
    screenW = h.width || 1920; screenH = h.height || 1080;
    const wins = h.windows || [];
    document.getElementById('meta').textContent = `${h.width}x${h.height} | ${h.last_capture_ms}ms SHM+TurboJPEG | Dexter CUDA Graph: ${h.gpu_vla_loaded ? 'LIVE' : 'off'}`;
    document.getElementById('wins').textContent = wins.map(w => `${w.title} (${w.pid})`).join(' | ') || 'No windows on :99';
    document.getElementById('empty-card').classList.toggle('hidden', wins.length > 0);
  } catch {}
}, 1000);
setInterval(async () => {
  try {
    const r = await (await fetch('/pointer')).json();
    const p = r.pointer;
    document.getElementById('sight-pill').textContent = p && p.fresh ? `SIGHT: ${p.source} (${p.gesture})` : 'SIGHT: idle';
    if (activeView === 'ghost') drawHud(p);
  } catch {}
}, 50);
</script></body></html>"""


def _render_viewer_html(token: str | None = None) -> str:
    html = VIEWER_HTML.replace("__HOST__", os.uname().nodename)
    if token:
        inject = (
            "<script>(function(){"
            f"const t={json.dumps(token)};"
            "const of=window.fetch;"
            "window.fetch=function(u,o){o=o||{};"
            "const h=new Headers(o.headers||{});"
            "h.set('Authorization','Bearer '+t);"
            "o.headers=h;return of(u,o);};"
            "})();</script>"
        )
        html = html.replace("</head>", inject + "</head>", 1)
    return html


class _ThreadingHTTPServer(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True
    allow_reuse_address = True


def make_handler(
    rt: UnifiedGhosthand,
    *,
    auth_token: str | None = None,
    require_auth: bool = True,
    allow_launch: bool | None = None,
):
    if require_auth and not auth_token:
        auth_token = load_or_create_auth_token()
    if allow_launch is None:
        allow_launch = os.environ.get("GHOSTHAND_ALLOW_LAUNCH") == "1"

    class Handler(http.server.BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"
        disable_nagle_algorithm = True

        def log_message(self, format: str, *args: Any) -> None:  # noqa: A002
            return

        def _authorized(self) -> bool:
            if not require_auth:
                return True
            return check_bearer_auth(self.headers, auth_token)

        def _require_auth(self) -> bool:
            if self._authorized():
                return True
            self._send_json(
                401,
                {"ok": False, "error": "unauthorized: bearer token required"},
                {"WWW-Authenticate": "Bearer"},
            )
            return False

        def _cors_headers(self) -> dict[str, str]:
            origin = allowed_cors_origin(self.headers.get("Origin"))
            if not origin:
                return {}
            return {
                "Access-Control-Allow-Origin": origin,
                "Vary": "Origin",
                "Access-Control-Allow-Methods": "GET, POST, OPTIONS",
                "Access-Control-Allow-Headers": "Content-Type, Authorization",
            }

        def _send_json(self, code: int, obj: Any, extra_headers: dict[str, str] | None = None) -> None:
            raw = json.dumps(obj).encode("utf-8")
            self.send_response(code)
            for k, v in self._cors_headers().items():
                self.send_header(k, v)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(raw)))
            for k, v in (extra_headers or {}).items():
                self.send_header(k, v)
            self.end_headers()
            self.wfile.write(raw)

        def do_OPTIONS(self) -> None:
            self.send_response(204)
            for k, v in self._cors_headers().items():
                self.send_header(k, v)
            self.send_header("Content-Length", "0")
            self.end_headers()

        def do_GET(self) -> None:
            if not self._require_auth():
                return
            path = self.path.split("?", 1)[0]
            if path in ("/", "/index.html"):
                raw = _render_viewer_html(auth_token if require_auth else None).encode("utf-8")
                self.send_response(200)
                self.send_header("Content-Type", "text/html; charset=utf-8")
                self.send_header("Cache-Control", "no-store")
                self.send_header("Content-Length", str(len(raw)))
                self.end_headers()
                self.wfile.write(raw)
                return
            if path in ("/health", "/status"):
                self._send_json(200, {
                    "ok": True,
                    "architecture": "unified-single-daemon",
                    "version": SERVER_VERSION,
                    "display": rt.ghost_display,
                    "width": rt.width,
                    "height": rt.height,
                    "cancel_seq": getattr(rt, "_cancel_seq", 0),
                    "gpu_vla_loaded": rt.vision.loaded,
                    "last_capture_ms": rt.last_capture_ms,
                    "engines": {
                        "mit_shm": rt.ghost_shm is not None,
                        "turbojpeg_simd": _TURBOJPEG.available,
                        "gpu_cuda_ncc": True,
                        "direct_c_atspi": rt.atspi.available,
                        "direct_xtest_mouse_keyboard": True,
                        "fast_x11_window_index": True,
                    },
                    "windows": rt.list_windows("ghost"),
                })
                return
            if path == "/windows":
                self._send_json(200, {"display": rt.ghost_display, "windows": rt.list_windows("ghost")})
                return
            if path == "/desktop/blocked":
                self._send_json(200, {"ok": True, "blocked": rt.desktop_input_blocked()})
                return
            if path in ("/pointer", "/sight/pointer"):
                self._send_json(200, {"ok": True, "pointer": rt.get_pointer(), "cancel_seq": rt._cancel_seq})
                return
            if path in ("/reflex/snapshot", "/reflex/wait_snapshot"):
                import urllib.parse as _up
                qs = _up.parse_qs(self.path.split("?", 1)[1] if "?" in self.path else "")
                ws = (qs.get("workspace") or ["ghost"])[0].lower()
                max_side = int((qs.get("max_side") or ["1280"])[0])
                quality = int((qs.get("quality") or ["72"])[0])
                try:
                    if path == "/reflex/snapshot":
                        prefetch = (qs.get("prefetch") or ["0"])[0].lower() in ("1", "true", "yes")
                        use_prefetch = (qs.get("use_prefetch") or ["0"])[0].lower() in ("1", "true", "yes")
                        fov_raw = qs.get("foveate")
                        foveate = None if not fov_raw else (fov_raw[0].lower() not in ("0", "false", "no"))
                        zx_raw, zy_raw = qs.get("zoom_x"), qs.get("zoom_y")
                        zoom_xy = (int(zx_raw[0]), int(zy_raw[0])) if (zx_raw and zy_raw) else None
                        payload = rt.reflex_snapshot(
                            workspace=ws,
                            max_side=max_side,
                            quality=quality,
                            prefetch=prefetch,
                            use_prefetch=use_prefetch,
                            foveate=foveate,
                            zoom_xy=zoom_xy,
                        )
                    else:
                        max_wait_ms = float((qs.get("max_wait_ms") or ["220"])[0])
                        poll_ms = float((qs.get("poll_ms") or ["5"])[0])
                        roi_crop = (qs.get("roi_crop") or ["1"])[0].lower() not in ("0", "false", "no")
                        payload = rt.reflex_wait_snapshot(
                            workspace=ws,
                            max_side=max_side,
                            quality=quality,
                            max_wait_ms=max_wait_ms,
                            poll_ms=poll_ms,
                            roi_crop=roi_crop,
                        )
                    self._send_json(200, payload)
                except Exception as err:
                    self._send_json(503, {"ok": False, "error": str(err)})
                return
            if path == "/frame.jpg":
                qs = self.path.split("?", 1)[1] if "?" in self.path else ""
                ws = "desktop" if "workspace=desktop" in qs else "ghost"
                try:
                    jpg, ms, fw, fh = rt.capture_workspace_jpeg(workspace=ws)
                except Exception as err:
                    self._send_json(503, {"ok": False, "error": str(err)})
                    return
                self.send_response(200)
                self.send_header("Content-Type", "image/jpeg")
                self.send_header("Content-Length", str(len(jpg)))
                self.send_header("X-Capture-Ms", f"{ms:.2f}")
                self.send_header("X-Frame-Width", str(fw))
                self.send_header("X-Frame-Height", str(fh))
                self.end_headers()
                self.wfile.write(jpg)
                return
            if path == "/stream.mjpg":
                self.send_response(200)
                self.send_header("Content-Type", "multipart/x-mixed-replace; boundary=frame")
                self.send_header("Cache-Control", "no-store")
                self.end_headers()
                try:
                    while True:
                        t0 = time.perf_counter()
                        jpg, _ = rt.capture_ghost_jpeg(quality=72)
                        hdr = f"--frame\r\nContent-Type: image/jpeg\r\nContent-Length: {len(jpg)}\r\n\r\n".encode()
                        self.wfile.write(hdr + jpg + b"\r\n")
                        self.wfile.flush()
                        sleep_s = max(0.005, 0.045 - (time.perf_counter() - t0))
                        time.sleep(sleep_s)
                except Exception:
                    return
            self.send_error(404)

        def do_POST(self) -> None:
            if not self._require_auth():
                return
            path = self.path.split("?", 1)[0]
            try:
                cl = int(self.headers.get("Content-Length") or 0)
            except ValueError:
                self._send_json(400, {"ok": False, "error": "invalid Content-Length"})
                return
            if cl < 0 or cl > MAX_REQUEST_BODY_BYTES:
                self._send_json(413, {"ok": False, "error": "request body too large"})
                return
            try:
                body = json.loads(self.rfile.read(cl).decode("utf-8")) if cl > 0 else {}
            except (ValueError, UnicodeDecodeError) as err:
                self._send_json(400, {"ok": False, "error": f"invalid JSON body: {err}"})
                return
            if not isinstance(body, dict):
                self._send_json(400, {"ok": False, "error": "JSON body must be an object"})
                return
            agent = path == "/mcp"  # voice, gaze and the reflex loop act at once and send their own /cancel
            with rt.action_scope(self._caller_gone if agent else None, must_name_window=agent):
                try:
                    self._answer_post(path, body)
                except (BrokenPipeError, ConnectionResetError):
                    self.close_connection = True  # the caller is gone, so there is nobody to answer

        def _caller_gone(self) -> bool:
            try:
                return self.connection.recv(1, socket.MSG_PEEK | socket.MSG_DONTWAIT) == b""
            except BlockingIOError:
                return False  # still connected, with nothing more to say
            except OSError:
                return True

        def _answer_post(self, path: str, body: dict[str, Any]) -> None:
            if path == "/mcp":
                method = body.get("method")
                req_id = body.get("id")
                params = body.get("params") or {}
                sid = self.headers.get("Mcp-Session-Id") or uuid.uuid4().hex
                if req_id is None and str(method or "").startswith("notifications/"):
                    self.send_response(202)
                    self.send_header("Content-Length", "0")
                    self.send_header("Mcp-Session-Id", sid)
                    self.end_headers()
                    return
                try:
                    if method == "initialize":
                        res = {
                            "protocolVersion": PROTOCOL_VERSION,
                            "capabilities": {"tools": {}},
                            "serverInfo": {"name": "cua-ghosthand", "version": SERVER_VERSION},
                        }
                    elif method == "tools/list":
                        res = {"tools": rt.mcp_tools_list()}
                    elif method == "tools/call":
                        res = rt.mcp_call_tool(str(params.get("name") or ""), dict(params.get("arguments") or {}))
                    elif method == "ping":
                        res = {}
                    else:
                        self._send_json(200, {"jsonrpc": "2.0", "id": req_id, "error": {"code": -32601, "message": f"Unknown method: {method}"}}, {"Mcp-Session-Id": sid})
                        return
                    self._send_json(200, {"jsonrpc": "2.0", "id": req_id, "result": res}, {"Mcp-Session-Id": sid})
                except Exception as err:
                    self._send_json(200, {"jsonrpc": "2.0", "id": req_id, "error": {"code": -32000, "message": str(err)}}, {"Mcp-Session-Id": sid})
                return

            if path == "/launch":
                if not allow_launch:
                    self._send_json(
                        403,
                        {
                            "ok": False,
                            "error": "/launch is disabled; set GHOSTHAND_ALLOW_LAUNCH=1 to enable",
                        },
                    )
                    return
                try:
                    validate_launch_target(str(body.get("command") or ""), body.get("args"))
                    self._send_json(200, rt.launch_app(str(body.get("command") or ""), body.get("args"), workspace="ghost"))
                except PermissionError as err:
                    self._send_json(403, {"ok": False, "error": str(err)})
                except (ValueError, FileNotFoundError) as err:
                    self._send_json(400, {"ok": False, "error": str(err)})
                except Exception as err:
                    self._send_json(400, {"ok": False, "error": str(err)})
                return
            if path == "/close":
                self._send_json(200, rt.close_apps(pid=body.get("pid"), all_apps=bool(body.get("all"))))
                return
            if path == "/prewarm":
                try:
                    self._send_json(200, rt.prewarm(
                        workspace=str(body.get("workspace") or "ghost"),
                        window_title=body.get("window_title"),
                        pid=body.get("pid"),
                    ))
                except Exception as err:
                    self._send_json(400, {"ok": False, "error": str(err)})
                return
            if path == "/observe":
                try:
                    res = rt.mcp_call_tool("cua_observe", body)
                    txt = (res.get("content") or [{}])[0].get("text") or "{}"
                    obj = json.loads(txt)
                    obj["ok"] = True
                    self._send_json(200, obj)
                except Exception as err:
                    self._send_json(400, {"ok": False, "error": str(err)})
                return
            if path == "/do":
                try:
                    res = rt.mcp_call_tool("cua_do", body)
                    txt = (res.get("content") or [{}])[0].get("text") or "{}"
                    self._send_json(200, json.loads(txt))
                except Exception as err:
                    self._send_json(400, {"ok": False, "error": str(err)})
                return
            if path == "/decide":
                try:
                    res = rt.mcp_call_tool("cua_decide", body)
                    txt = (res.get("content") or [{}])[0].get("text") or "{}"
                    self._send_json(200, json.loads(txt))
                except Exception as err:
                    self._send_json(400, {"ok": False, "error": str(err)})
                return
            if path == "/act_intent":
                try:
                    self._send_json(200, rt.act_intent(
                        str(body.get("goal") or ""),
                        workspace=str(body.get("workspace") or "ghost"),
                        window_title=body.get("window_title"),
                        pid=body.get("pid"),
                        act_min_confidence=float(body.get("act_min_confidence") or 0.70),
                        verify=bool(body.get("verify", True)),
                        allow_vision_fallback=bool(body.get("allow_vision_fallback", True)),
                        state_id=body.get("state_id"),
                        max_visual_drift=float(body.get("max_visual_drift", 0.06)),
                        idempotency_key=body.get("idempotency_key"),
                        deadline_ms=float(body["deadline_ms"]) if body.get("deadline_ms") is not None else None,
                    ))
                except Exception as err:
                    self._send_json(400, {"ok": False, "error": str(err)})
                return
            if path == "/pointer/update":
                try:
                    self._send_json(200, rt.update_pointer(body))
                except Exception as err:
                    self._send_json(400, {"ok": False, "error": str(err)})
                return
            if path == "/sight/read_region":
                try:
                    self._send_json(200, rt.sight_read_region(
                        x=body.get("x"),
                        y=body.get("y"),
                        radius=int(body.get("radius") or 320),
                        workspace=str(body.get("workspace") or "desktop"),
                        include_image=bool(body.get("include_image", False)),
                    ))
                except Exception as err:
                    self._send_json(400, {"ok": False, "error": str(err)})
                return
            if path == "/cancel":
                self._send_json(200, {"ok": True, "cancelled": True, "cancel_seq": rt.request_stop()})
                return
            if path == "/takeover":
                self._send_json(200, rt.trigger_takeover(reason=str(body.get("reason") or "human_takeover")))
                return
            if path == "/coach/highlight":
                try:
                    self._send_json(200, rt.coach_highlight(
                        x=int(body.get("x") or 0),
                        y=int(body.get("y") or 0),
                        label=str(body.get("label") or ""),
                        kind=str(body.get("kind") or "coach"),
                        ttl_s=float(body.get("ttl_s") or 4.5),
                        clear=bool(body.get("clear", False)),
                    ))
                except Exception as err:
                    self._send_json(400, {"ok": False, "error": str(err)})
                return
            if path == "/coach/clear":
                self._send_json(200, rt.coach_highlight(clear=True))
                return
            if path == "/route_intent":
                try:
                    import ghosthand_decider as _decider
                    ws = str(body.get("workspace") or "ghost")
                    has_wins = bool(rt.list_windows(ws))
                    out = _decider.route_voice_intent(str(body.get("utterance") or body.get("text") or ""), has_active_windows=has_wins)
                    self._send_json(200, {"ok": True, **out})
                except Exception as err:
                    self._send_json(400, {"ok": False, "error": str(err)})
                return
            self.send_error(404)

    return Handler


def main() -> None:
    ap = argparse.ArgumentParser(description="Unified Ghosthand Reflex Daemon")
    ap.add_argument("--host", default=DEFAULT_HOST)
    ap.add_argument("--port", type=int, default=DEFAULT_PORT)
    ap.add_argument("--display", default=DEFAULT_GHOST_DISPLAY)
    ap.add_argument("--width", type=int, default=DEFAULT_WIDTH)
    ap.add_argument("--height", type=int, default=DEFAULT_HEIGHT)
    ap.add_argument("--no-model", action="store_true")
    ap.add_argument("--eager-model", action="store_true", help="eagerly load Dexter-1-0.8B at boot instead of lazy-loading on first Tier-2 call")
    ap.add_argument("--vla-idle-unload", type=float, default=300.0, help="seconds of idle before unloading Dexter-1-0.8B from VRAM (0 disables)")
    ap.add_argument("--no-auth", action="store_true", help="disable bearer-token auth (local testing only)")
    ap.add_argument("--token-file", default=None, help="override bearer token file path")
    args = ap.parse_args()

    require_auth = not args.no_auth
    auth_token = load_or_create_auth_token(token_path=args.token_file) if require_auth else None
    rt = UnifiedGhosthand(args.display, args.width, args.height)
    rt.vision.allow_lazy_load = not args.no_model
    rt.vision.idle_unload_s = max(0.0, float(args.vla_idle_unload))
    rt.start(load_model=(bool(args.eager_model) and not args.no_model))
    if rt.vision.allow_lazy_load:
        rt.vision.start_reaper()
    srv = _ThreadingHTTPServer(
        (args.host, args.port),
        make_handler(rt, auth_token=auth_token, require_auth=require_auth),
    )

    def _stop(*_a: Any) -> None:
        threading.Thread(target=srv.shutdown, daemon=True).start()

    signal.signal(signal.SIGTERM, _stop)
    signal.signal(signal.SIGINT, _stop)
    auth_note = "auth=on" if require_auth else "auth=OFF"
    print(f"Ghosthand Unified Daemon ready: viewer=http://{args.host}:{args.port}/ mcp=http://{args.host}:{args.port}/mcp vla={rt.vision.loaded} {auth_note}", flush=True)
    try:
        srv.serve_forever()
    finally:
        rt.stop()


if __name__ == "__main__":
    main()
