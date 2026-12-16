#!/usr/bin/env python3
"""Dexter-1-0.8B local GUI pointer MCP server for Modesty (`cua-pointer`).

Bridges Modesty's stdio MCP plugin layer to a running Dexter-1 VLA pointer server
(default ws://127.0.0.1:8766/ws, protocol v106) with cross-platform screen capture
via cua-driver and sub-millisecond mouse execution via X11/XTest (Linux) or
user32 (Windows).

Tools exposed:
- cua_pointer_status (read-only): Check Dexter server connectivity, model config,
  display geometry, and capture/input backends.
- cua_pointer_ground (read-only): Dry-run Dexter against a live screenshot (or
  image_path) with a virtual cursor to predict exact screen (x, y) coordinates and
  intended action without moving or clicking the real mouse.
- cua_pointer_act (mutating): Run Dexter's closed-loop VLA mouse controller for a
  natural-language instruction (click, double-click, right-click, drag, scroll,
  hover), returning outcome, final coordinates, post-action screenshot, and
  6-clock `_meta.cua_timings` for Modesty's CUA telemetry.
"""
from __future__ import annotations

import base64
import ctypes
import glob
import io
import json
import math
import os
import platform
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import uuid
from dataclasses import dataclass, replace
from pathlib import Path
from typing import Any

import msgpack
from PIL import Image, ImageChops
import websockets.exceptions
import websockets.sync.client

PROTOCOL_VERSION = 106
PACKAGE_VERSION = "0.1.0"
DEFAULT_WS_URL = "ws://127.0.0.1:8766/ws"
JPEG_QUALITY = 80
MAX_TIMEOUT_S = 30.0
DEFAULT_TIMEOUT_S = 12.0
GROUND_MAX_STEPS = 12
DOUBLE_PRESS = 2


# ---------------------------------------------------------------------------
# Environment & X11/Windows helpers
# ---------------------------------------------------------------------------

def resolve_linux_x11_env() -> dict[str, str]:
    """Resolve live DISPLAY and XAUTHORITY from systemd user env (GNOME Wayland/XWayland)."""
    env = os.environ.copy()
    if platform.system() != "Linux":
        return env

    sys_env: dict[str, str] = {}
    try:
        out = subprocess.check_output(
            ["systemctl", "--user", "show-environment"],
            text=True,
            timeout=2,
            stderr=subprocess.DEVNULL,
        )
        for line in out.splitlines():
            if "=" in line:
                k, v = line.split("=", 1)
                sys_env[k] = v
    except Exception:
        pass

    if not env.get("DISPLAY"):
        env["DISPLAY"] = sys_env.get("DISPLAY") or ":0"

    sys_xauth = sys_env.get("XAUTHORITY", "")
    if sys_xauth and os.access(sys_xauth, os.R_OK):
        env["XAUTHORITY"] = sys_xauth
    elif not env.get("XAUTHORITY") or not os.access(env["XAUTHORITY"], os.R_OK):
        uid = os.getuid()
        candidates = sorted(
            glob.glob(f"/run/user/{uid}/.mutter-Xwaylandauth.*"),
            key=lambda p: os.path.getmtime(p) if os.path.exists(p) else 0,
            reverse=True,
        )
        for cand in candidates:
            if os.access(cand, os.R_OK):
                env["XAUTHORITY"] = cand
                break

    # Apply to current process so ctypes XOpenDisplay sees the live cookie too.
    if env.get("DISPLAY"):
        os.environ["DISPLAY"] = env["DISPLAY"]
    if env.get("XAUTHORITY"):
        os.environ["XAUTHORITY"] = env["XAUTHORITY"]
    return env


def resolve_cua_driver_bin() -> str:
    override = os.environ.get("MODESTY_CUA_DRIVER_BIN", "").strip()
    if override and os.path.isfile(override):
        return override
    if platform.system() == "Windows":
        for cand in (
            r"C:\ProgramData\Contoso\Cua\bin\cua-driver.exe",
            str(Path(os.environ.get("LOCALAPPDATA", "")) / "cua-driver" / "cua-driver.exe"),
            str(Path.home() / ".local" / "bin" / "cua-driver.exe"),
        ):
            if cand and os.path.isfile(cand):
                return cand
    else:
        local_bin = str(Path.home() / ".local" / "bin" / "cua-driver")
        if os.path.isfile(local_bin):
            return local_bin
    found = shutil.which("cua-driver")
    return found or "cua-driver"


@dataclass(frozen=True)
class Rect:
    x: int
    y: int
    w: int
    h: int

    def to_map(self) -> dict[str, int]:
        return {"x": self.x, "y": self.y, "w": self.w, "h": self.h}

    @classmethod
    def from_map(cls, raw: dict[str, Any]) -> "Rect":
        return cls(int(raw["x"]), int(raw["y"]), int(raw["w"]), int(raw["h"]))

    def clamp_inside(self, display: "Rect") -> "Rect":
        x = max(display.x, min(self.x, display.x + display.w - 1))
        y = max(display.y, min(self.y, display.y + display.h - 1))
        w = max(1, min(self.w, display.x + display.w - x))
        h = max(1, min(self.h, display.y + display.h - y))
        return Rect(x, y, w, h)


@dataclass(frozen=True)
class ScreenPoint:
    x: int
    y: int


@dataclass(frozen=True)
class WindowInfo:
    pid: int
    window_id: int | None
    title: str
    app_name: str
    bounds: Rect


def norm_to_screen(x_norm: float, y_norm: float, rect: Rect) -> ScreenPoint:
    x = round(rect.x + min(max(x_norm, 0.0), 1.0) * rect.w)
    y = round(rect.y + min(max(y_norm, 0.0), 1.0) * rect.h)
    return ScreenPoint(
        x=min(max(x, rect.x), rect.x + rect.w - 1),
        y=min(max(y, rect.y), rect.y + rect.h - 1),
    )


def screen_to_norm(point: ScreenPoint, rect: Rect) -> tuple[float, float]:
    x = max(0.0, min(1.0, (point.x - rect.x) / max(1, rect.w)))
    y = max(0.0, min(1.0, (point.y - rect.y) / max(1, rect.h)))
    return x, y


# ---------------------------------------------------------------------------
# Fast native mouse backend (X11/XTest on Linux, user32 on Windows)
# ---------------------------------------------------------------------------

class MouseBackend:
    name: str = "noop"

    def position(self) -> ScreenPoint:
        raise NotImplementedError

    def apply(self, pos: ScreenPoint, left_down: bool, right_down: bool, scroll_ticks: int) -> None:
        raise NotImplementedError

    def release_all(self) -> None:
        pass


class LinuxXTestMouse(MouseBackend):
    name = "linux-xtest"

    def __init__(self) -> None:
        resolve_linux_x11_env()
        self.x11 = ctypes.CDLL("libX11.so.6")
        self.xtst = ctypes.CDLL("libXtst.so.6")

        self.x11.XOpenDisplay.argtypes = [ctypes.c_char_p]
        self.x11.XOpenDisplay.restype = ctypes.c_void_p
        self.x11.XDefaultRootWindow.argtypes = [ctypes.c_void_p]
        self.x11.XDefaultRootWindow.restype = ctypes.c_ulong
        self.x11.XFlush.argtypes = [ctypes.c_void_p]
        self.x11.XCloseDisplay.argtypes = [ctypes.c_void_p]
        self.x11.XQueryPointer.argtypes = [
            ctypes.c_void_p, ctypes.c_ulong,
            ctypes.POINTER(ctypes.c_ulong), ctypes.POINTER(ctypes.c_ulong),
            ctypes.POINTER(ctypes.c_int), ctypes.POINTER(ctypes.c_int),
            ctypes.POINTER(ctypes.c_int), ctypes.POINTER(ctypes.c_int),
            ctypes.POINTER(ctypes.c_uint),
        ]
        self.x11.XQueryPointer.restype = ctypes.c_int

        self.xtst.XTestFakeMotionEvent.argtypes = [
            ctypes.c_void_p, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_ulong
        ]
        self.xtst.XTestFakeButtonEvent.argtypes = [
            ctypes.c_void_p, ctypes.c_uint, ctypes.c_int, ctypes.c_ulong
        ]

        self.dpy = self.x11.XOpenDisplay(None)
        if not self.dpy:
            raise RuntimeError("XOpenDisplay failed; check DISPLAY and XAUTHORITY")
        self.root = self.x11.XDefaultRootWindow(self.dpy)
        self._left_held = False
        self._right_held = False

    def position(self) -> ScreenPoint:
        rr, cr = ctypes.c_ulong(), ctypes.c_ulong()
        rx, ry, wx, wy = ctypes.c_int(), ctypes.c_int(), ctypes.c_int(), ctypes.c_int()
        mask = ctypes.c_uint()
        self.x11.XQueryPointer(
            self.dpy, self.root,
            ctypes.byref(rr), ctypes.byref(cr),
            ctypes.byref(rx), ctypes.byref(ry),
            ctypes.byref(wx), ctypes.byref(wy),
            ctypes.byref(mask),
        )
        return ScreenPoint(rx.value, ry.value)

    def apply(self, pos: ScreenPoint, left_down: bool, right_down: bool, scroll_ticks: int) -> None:
        self.xtst.XTestFakeMotionEvent(self.dpy, -1, int(pos.x), int(pos.y), 0)
        if left_down != self._left_held:
            self.xtst.XTestFakeButtonEvent(self.dpy, 1, 1 if left_down else 0, 0)
            self._left_held = left_down
        if right_down != self._right_held:
            self.xtst.XTestFakeButtonEvent(self.dpy, 3, 1 if right_down else 0, 0)
            self._right_held = right_down
        if scroll_ticks != 0:
            btn = 4 if scroll_ticks > 0 else 5
            for _ in range(min(abs(scroll_ticks), 12)):
                self.xtst.XTestFakeButtonEvent(self.dpy, btn, 1, 0)
                self.xtst.XTestFakeButtonEvent(self.dpy, btn, 0, 0)
        self.x11.XFlush(self.dpy)

    def release_all(self) -> None:
        if self._left_held:
            self.xtst.XTestFakeButtonEvent(self.dpy, 1, 0, 0)
            self._left_held = False
        if self._right_held:
            self.xtst.XTestFakeButtonEvent(self.dpy, 3, 0, 0)
            self._right_held = False
        self.x11.XFlush(self.dpy)


class WindowsUser32Mouse(MouseBackend):
    name = "windows-user32"

    MOUSEEVENTF_LEFTDOWN = 0x0002
    MOUSEEVENTF_LEFTUP = 0x0004
    MOUSEEVENTF_RIGHTDOWN = 0x0008
    MOUSEEVENTF_RIGHTUP = 0x0010
    MOUSEEVENTF_WHEEL = 0x0800

    class _POINT(ctypes.Structure):
        _fields_ = [("x", ctypes.c_long), ("y", ctypes.c_long)]

    def __init__(self) -> None:
        windll = getattr(ctypes, "windll", None)
        if windll is None:
            raise RuntimeError("ctypes.windll is only available on Windows")
        self.user32 = windll.user32
        self._left_held = False
        self._right_held = False

    def position(self) -> ScreenPoint:
        pt = self._POINT()
        self.user32.GetCursorPos(ctypes.byref(pt))
        return ScreenPoint(int(pt.x), int(pt.y))

    def apply(self, pos: ScreenPoint, left_down: bool, right_down: bool, scroll_ticks: int) -> None:
        self.user32.SetCursorPos(int(pos.x), int(pos.y))
        if left_down != self._left_held:
            flag = self.MOUSEEVENTF_LEFTDOWN if left_down else self.MOUSEEVENTF_LEFTUP
            self.user32.mouse_event(flag, 0, 0, 0, 0)
            self._left_held = left_down
        if right_down != self._right_held:
            flag = self.MOUSEEVENTF_RIGHTDOWN if right_down else self.MOUSEEVENTF_RIGHTUP
            self.user32.mouse_event(flag, 0, 0, 0, 0)
            self._right_held = right_down
        if scroll_ticks != 0:
            self.user32.mouse_event(self.MOUSEEVENTF_WHEEL, 0, 0, int(scroll_ticks) * 120, 0)

    def release_all(self) -> None:
        if self._left_held:
            self.user32.mouse_event(self.MOUSEEVENTF_LEFTUP, 0, 0, 0, 0)
            self._left_held = False
        if self._right_held:
            self.user32.mouse_event(self.MOUSEEVENTF_RIGHTUP, 0, 0, 0, 0)
            self._right_held = False


class VirtualMouse(MouseBackend):
    """Dry-run virtual mouse for read-only coordinate grounding (zero real OS input)."""
    name = "virtual"

    def __init__(self, start: ScreenPoint) -> None:
        self.pos = start
        self.left_down = False
        self.right_down = False
        self.scroll_total = 0
        self.first_click_pos: ScreenPoint | None = None
        self.first_click_button: str | None = None
        self.moves: list[ScreenPoint] = []
        self.events: list[tuple[ScreenPoint, bool, bool, int]] = []

    def position(self) -> ScreenPoint:
        return self.pos

    def apply(self, pos: ScreenPoint, left_down: bool, right_down: bool, scroll_ticks: int) -> None:
        self.pos = pos
        self.moves.append(pos)
        self.events.append((pos, left_down, right_down, scroll_ticks))
        if left_down and not self.left_down and self.first_click_pos is None:
            self.first_click_pos = pos
            self.first_click_button = "left"
        if right_down and not self.right_down and self.first_click_pos is None:
            self.first_click_pos = pos
            self.first_click_button = "right"
        self.left_down = left_down
        self.right_down = right_down
        self.scroll_total += scroll_ticks


def create_mouse_backend() -> MouseBackend:
    system = platform.system()
    if system == "Linux":
        return LinuxXTestMouse()
    if system == "Windows":
        return WindowsUser32Mouse()
    raise RuntimeError(f"Unsupported OS for native mouse control: {system}")


# ---------------------------------------------------------------------------
# Human-takeover safety (pointer movement + double-Esc kill switch)
# ---------------------------------------------------------------------------

class SafetyMonitor:
    """Detects user interference during CUA playback.

    Triggers when:
    - The real pointer moves more than ``pointer_delta_px`` from the expected
      position (last commanded point in cursor mode, or baseline in background mode).
    - Escape is pressed twice within ``esc_double_window_s`` (kill switch).
    """

    def __init__(
        self,
        *,
        real_position_fn: Any,
        cursor_control: bool,
        baseline: ScreenPoint,
        enabled: bool = True,
        pointer_delta_px: int = 12,
        esc_double_window_s: float = 0.9,
    ) -> None:
        self.real_position_fn = real_position_fn
        self.cursor_control = cursor_control
        self.expected = baseline
        self.enabled = enabled
        self.pointer_delta_px = pointer_delta_px
        self.esc_double_window_s = esc_double_window_s
        self._esc_was_down = False
        self._last_esc_press = 0.0
        self._x11 = None
        self._x11_display = None
        self._win_user32 = None
        if enabled and platform.system() == "Windows":
            windll = getattr(ctypes, "windll", None)
            if windll is not None:
                self._win_user32 = windll.user32
        if enabled and platform.system() == "Linux":
            try:
                resolve_linux_x11_env()
                self._x11 = ctypes.CDLL("libX11.so.6")
                self._x11.XOpenDisplay.argtypes = [ctypes.c_char_p]
                self._x11.XOpenDisplay.restype = ctypes.c_void_p
                self._x11.XQueryKeymap.argtypes = [ctypes.c_void_p, ctypes.c_char_p]
                self._x11.XQueryKeymap.restype = ctypes.c_int
                self._x11_display = self._x11.XOpenDisplay(None)
            except Exception:
                self._x11 = None
                self._x11_display = None

    def note_commanded(self, pos: ScreenPoint) -> None:
        if self.cursor_control:
            self.expected = pos

    def _esc_down(self) -> bool:
        if self._win_user32 is not None:
            try:
                return bool(self._win_user32.GetAsyncKeyState(0x1B) & 0x8000)
            except Exception:
                return False
        if self._x11 is not None and self._x11_display:
            try:
                buf = ctypes.create_string_buffer(32)
                if not self._x11.XQueryKeymap(self._x11_display, buf):
                    return False
                keycode = 9  # X11 Escape
                return bool(buf.raw[keycode // 8] & (1 << (keycode % 8)))
            except Exception:
                return False
        return False

    def poll(self) -> str | None:
        if not self.enabled:
            return None
        now = time.monotonic()
        esc_down = self._esc_down()
        if esc_down and not self._esc_was_down:
            if self._last_esc_press and (now - self._last_esc_press) <= self.esc_double_window_s:
                self._last_esc_press = 0.0
                return "escape_kill_switch"
            self._last_esc_press = now
        self._esc_was_down = esc_down

        try:
            actual = self.real_position_fn()
        except Exception:
            return None
        dx = actual.x - self.expected.x
        dy = actual.y - self.expected.y
        if (dx * dx + dy * dy) > (self.pointer_delta_px * self.pointer_delta_px):
            return "user_pointer_moved"
        return None


# ---------------------------------------------------------------------------
# Instruction intent parsing & accessibility-tree matching
# ---------------------------------------------------------------------------

ACTIONABLE_ROLES = {
    "button", "pushbutton", "push button", "togglebutton", "toggle button",
    "link", "menuitem", "menu item", "menuitemcheckbox", "menuitemradio",
    "tab", "checkbox", "check box", "radio", "combobox", "combo box",
    "entry", "textfield", "text field", "text", "spinbutton", "treeitem",
    "listitem", "toolbarbutton", "colorchooser", "menubutton",
}


def parse_instruction_intent(instruction: str, target_text: str | None = None) -> tuple[str, list[str]]:
    lower = instruction.lower()
    if re.search(r"\bdrag\b", lower):
        kind = "drag"
    elif re.search(r"\bscroll\b", lower):
        kind = "scroll"
    elif re.search(r"\b(hover|move (the )?cursor|move pointer)\b", lower):
        kind = "hover"
    elif re.search(r"\btriple[- ]?click\b", lower):
        kind = "triple_click"
    elif re.search(r"\bdouble[- ]?click\b", lower):
        kind = "double_click"
    elif re.search(r"\bright[- ]?click\b", lower):
        kind = "right_click"
    elif re.search(r"\b(click|tap|hit|press|select|choose)\b", lower):
        kind = "click"
    else:
        kind = "click"

    if target_text and target_text.strip():
        return kind, [target_text.strip()]

    candidates: list[str] = []
    # Quoted substrings are strong explicit UI labels (e.g. 'Click "Change Difficulty" in Mines').
    for q in re.findall(r'["\']([^"\']{1,60})["\']', instruction):
        q = q.strip()
        if q and q not in candidates:
            candidates.append(q)

    remainder = instruction.strip().strip("\"'")
    remainder = re.sub(
        r"^(please\s+)?(double[- ]?click|right[- ]?click|triple[- ]?click|click|press|tap|hit|select|choose|open)\s+(on\s+)?(the\s+)?",
        "",
        remainder,
        flags=re.IGNORECASE,
    ).strip().strip("\"'")
    # Strip trailing context clauses like "on the calculator", "in the Mines window", "to reveal it".
    cleaned = re.sub(
        r"\s+(in|on)\s+(the\s+)?[a-z0-9 _-]{2,40}(\s+(window|app|dialog|panel|toolbar|menu|grid|screen))?$",
        "",
        remainder,
        flags=re.IGNORECASE,
    ).strip()
    cleaned = re.sub(r"\s+to\s+[a-z0-9 _-]{2,40}$", "", cleaned, flags=re.IGNORECASE).strip()

    for base in (remainder, cleaned):
        if not base:
            continue
        if base not in candidates:
            candidates.append(base)
        stripped = re.sub(
            r"\s+(button|link|tab|icon|menu item|menuitem|option|checkbox|check box|item|field|folder|key|toggle)$",
            "",
            base,
            flags=re.IGNORECASE,
        ).strip()
        if stripped and stripped not in candidates:
            candidates.append(stripped)
        no_prefix = re.sub(
            r"^(digit|number|key|symbol|button)\s+",
            "",
            stripped,
            flags=re.IGNORECASE,
        ).strip().strip("\"'")
        if no_prefix and no_prefix not in candidates:
            candidates.append(no_prefix)
    return kind, candidates


_SYMBOL_LABELS = {"+", "-", "=", ".", "/", "*", "%", "\u2212", "\u00f7", "\u00d7"}


def _normalize_label(text: Any) -> str:
    raw = str(text or "").strip()
    if raw in _SYMBOL_LABELS:
        return "-" if raw == "\u2212" else ("x" if raw == "\u00d7" else raw)
    s = raw.lower().replace("&", "").replace("\u00d7", " x ").replace("\u2212", "-")
    s = re.sub(r"[^a-z0-9+\-=./%]+", " ", s)
    return " ".join(s.split())


def score_accessibility_element(el: dict[str, Any], candidates: list[str]) -> int:
    label = _normalize_label(el.get("label") or el.get("name") or el.get("value") or "")
    if not label:
        return 0
    role = _normalize_label(el.get("role"))
    actionable = role in ACTIONABLE_ROLES
    best = 0
    for raw in candidates:
        target = _normalize_label(raw)
        if not target:
            continue
        if label == target:
            score = 100
        elif len(target) < 2:
            # 1-char targets (e.g. "2", "+", "=") only match exact labels to avoid false positives.
            continue
        elif label.startswith(target + " ") or label.startswith(target):
            score = 80
        elif target in label:
            score = 60
        elif len(label) >= 3 and label in target:
            score = 45
        else:
            continue
        if actionable:
            score += 25
        if el.get("enabled") is False:
            score -= 60
        frame = el.get("frame")
        if isinstance(frame, dict) and all(k in frame for k in ("x", "y", "w", "h")):
            score += 5
        best = max(best, score)
    return best


def find_best_accessibility_element(elements: list[dict[str, Any]], candidates: list[str]) -> dict[str, Any] | None:
    best_el = None
    best_score = 0
    for el in elements:
        if not isinstance(el, dict):
            continue
        score = score_accessibility_element(el, candidates)
        if score > best_score:
            best_score = score
            best_el = el
    if best_el is None or best_score < 60:
        return None
    return best_el


# ---------------------------------------------------------------------------
# Cross-platform screen capture & window lookup via cua-driver
# ---------------------------------------------------------------------------

def visual_diff_images(
    before: Image.Image,
    after: Image.Image,
    *,
    pixel_threshold: int = 8,
    changed_pct_threshold: float = 0.05,
) -> dict[str, Any]:
    """Fast perceptual pixel-diff on 160x90 RGB thumbnails (~1 ms)."""
    size = (160, 90)
    b_small = before.convert("RGB").resize(size, Image.Resampling.BILINEAR)
    a_small = after.convert("RGB").resize(size, Image.Resampling.BILINEAR)
    diff = ImageChops.difference(b_small, a_small)
    raw = diff.tobytes()
    total_pixels = size[0] * size[1]
    changed_pixels = 0
    delta_sum = 0
    for i in range(0, len(raw), 3):
        d = max(raw[i], raw[i + 1], raw[i + 2])
        delta_sum += d
        if d >= pixel_threshold:
            changed_pixels += 1
    changed_pct = (changed_pixels / max(1, total_pixels)) * 100.0
    mean_delta = delta_sum / max(1, total_pixels)
    return {
        "changed": changed_pct >= changed_pct_threshold,
        "changed_pct": round(changed_pct, 3),
        "mean_delta": round(mean_delta, 3),
    }


class CuaScreenCapture:
    def __init__(self) -> None:
        self.cua_bin = resolve_cua_driver_bin()
        self.env = resolve_linux_x11_env()
        shm_dir = Path("/dev/shm") if Path("/dev/shm").is_dir() else Path(tempfile.gettempdir())
        self.tmp_path = str(shm_dir / f"modesty_dexter_cap_{os.getpid()}.png")
        self._display_rect_cache: tuple[float, Rect] | None = None
        self.session_label = f"modesty-cua-{os.getpid()}"
        self._window_context_primed: dict[tuple[int, int], float] = {}
        self._mcp_lock = threading.Lock()
        self._mcp_proc: subprocess.Popen[str] | None = None
        self._mcp_req_id = 0
        self.transport_mode = "subprocess"

    def _reset_mcp(self) -> None:
        proc = self._mcp_proc
        self._mcp_proc = None
        self.transport_mode = "subprocess"
        if proc is not None:
            try:
                proc.terminate()
                proc.wait(timeout=1.5)
            except Exception:
                try:
                    proc.kill()
                except Exception:
                    pass

    def _ensure_mcp(self) -> subprocess.Popen[str]:
        if self._mcp_proc is not None and self._mcp_proc.poll() is None:
            return self._mcp_proc
        self._reset_mcp()
        proc = subprocess.Popen(
            [self.cua_bin, "mcp"],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
            env=self.env,
        )
        assert proc.stdin is not None and proc.stdout is not None
        self._mcp_req_id += 1
        init_id = self._mcp_req_id
        proc.stdin.write(
            json.dumps(
                {
                    "jsonrpc": "2.0",
                    "id": init_id,
                    "method": "initialize",
                    "params": {
                        "protocolVersion": "2024-11-05",
                        "capabilities": {},
                        "clientInfo": {"name": "cua-pointer", "version": PACKAGE_VERSION},
                    },
                }
            )
            + "\n"
        )
        proc.stdin.flush()
        while True:
            line = proc.stdout.readline()
            if not line:
                proc.terminate()
                raise RuntimeError("cua-driver mcp exited during initialize")
            msg = json.loads(line)
            if msg.get("id") == init_id:
                if "error" in msg:
                    proc.terminate()
                    raise RuntimeError(f"cua-driver mcp init error: {msg['error']}")
                break
        proc.stdin.write(json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"}) + "\n")
        proc.stdin.flush()
        self._mcp_proc = proc
        self.transport_mode = "cua-driver-mcp"
        return proc

    def _call_cua_mcp(self, tool: str, args: dict[str, Any]) -> dict[str, Any]:
        with self._mcp_lock:
            proc = self._ensure_mcp()
            assert proc.stdin is not None and proc.stdout is not None
            self._mcp_req_id += 1
            req_id = self._mcp_req_id
            proc.stdin.write(
                json.dumps(
                    {
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "method": "tools/call",
                        "params": {"name": tool, "arguments": args},
                    }
                )
                + "\n"
            )
            proc.stdin.flush()
            while True:
                line = proc.stdout.readline()
                if not line:
                    self._reset_mcp()
                    raise RuntimeError("cua-driver mcp closed stdout")
                msg = json.loads(line)
                if msg.get("id") != req_id:
                    continue
                if "error" in msg:
                    raise RuntimeError(f"cua-driver {tool} rpc error: {msg['error']}")
                result = msg.get("result") or {}
                if result.get("isError"):
                    blocks = result.get("content") or []
                    err_txt = " ".join(str(b.get("text") or "") for b in blocks if isinstance(b, dict)).strip()
                    sc = result.get("structuredContent")
                    if sc and not err_txt:
                        err_txt = json.dumps(sc)
                    raise RuntimeError(f"cua-driver {tool} failed (rc=1): {err_txt[:300]}")
                sc = result.get("structuredContent")
                if isinstance(sc, dict):
                    return sc
                blocks = result.get("content") or []
                for b in blocks:
                    if isinstance(b, dict) and b.get("type") == "text":
                        txt = str(b.get("text") or "").strip()
                        if txt.startswith("{"):
                            return json.loads(txt)
                        return {"summary": txt}
                return {}

    def _call_cua(self, tool: str, args: dict[str, Any], timeout: float = 8.0) -> dict[str, Any]:
        # Prefer the persistent cua-driver mcp stdio pipe (~1.5 ms vs ~25 ms subprocess).
        if os.environ.get("MODESTY_CUA_DISABLE_MCP_PIPE", "").strip() != "1":
            try:
                return self._call_cua_mcp(tool, args)
            except RuntimeError as err:
                # Tool-level refusals (rc=1) must propagate immediately, not fall back.
                if "failed (rc=1):" in str(err):
                    raise
                self._reset_mcp()
            except Exception:
                self._reset_mcp()

        proc = subprocess.run(
            [self.cua_bin, "call", tool, json.dumps(args)],
            capture_output=True,
            text=True,
            timeout=timeout,
            env=self.env,
        )
        if proc.returncode != 0:
            err = (proc.stderr or proc.stdout or "").strip()
            raise RuntimeError(f"cua-driver {tool} failed (rc={proc.returncode}): {err[:300]}")
        return json.loads(proc.stdout)

    def display_rect(self) -> Rect:
        now = time.monotonic()
        if self._display_rect_cache is not None and now - self._display_rect_cache[0] < 10.0:
            return self._display_rect_cache[1]
        data = self._call_cua("get_screen_size", {})
        w = int(data.get("width") or data.get("screen_width") or 1920)
        h = int(data.get("height") or data.get("screen_height") or 1080)
        rect = Rect(0, 0, w, h)
        self._display_rect_cache = (now, rect)
        return rect

    def cursor_position(self) -> ScreenPoint:
        data = self._call_cua("get_cursor_position", {})
        return ScreenPoint(int(data["x"]), int(data["y"]))

    def _list_windows_raw(self) -> list[dict[str, Any]]:
        data = self._call_cua("list_windows", {})
        windows = data.get("windows") if isinstance(data, dict) else data
        return [w for w in windows if isinstance(w, dict)] if isinstance(windows, list) else []

    @staticmethod
    def _window_from_dict(win: dict[str, Any]) -> WindowInfo | None:
        pid = win.get("pid")
        if pid is None:
            return None
        frame = win.get("bounds") or win.get("frame") or win
        if all(k in frame for k in ("x", "y", "width", "height")):
            bounds = Rect(int(frame["x"]), int(frame["y"]), int(frame["width"]), int(frame["height"]))
        elif all(k in frame for k in ("x", "y", "w", "h")):
            bounds = Rect(int(frame["x"]), int(frame["y"]), int(frame["w"]), int(frame["h"]))
        else:
            return None
        wid = win.get("window_id")
        return WindowInfo(
            pid=int(pid),
            window_id=int(wid) if wid is not None else None,
            title=str(win.get("title") or win.get("name") or ""),
            app_name=str(win.get("app_name") or win.get("owner") or ""),
            bounds=bounds,
        )

    def resolve_window(self, *, window_title: str | None = None, pid: int | None = None) -> WindowInfo | None:
        windows = self._list_windows_raw()
        needle = (window_title or "").strip().lower()
        matches: list[tuple[int, int, WindowInfo]] = []
        for win in windows:
            if not win.get("is_on_screen", True):
                continue
            info = self._window_from_dict(win)
            if info is None:
                continue
            if pid is not None and info.pid != pid:
                continue
            if needle and needle not in info.title.lower() and needle not in info.app_name.lower():
                continue
            z = int(win.get("z_index") or 0)
            area = info.bounds.w * info.bounds.h
            # Prefer highest z_index (topmost window/modal dialog), then smaller dialog over fullscreen parent.
            matches.append((z, -area, info))
        if matches:
            matches.sort(key=lambda item: (item[0], item[1]), reverse=True)
            return matches[0][2]
        if window_title is None and pid is None:
            on_screen = [
                info
                for win in windows
                if win.get("is_on_screen", True)
                for info in [self._window_from_dict(win)]
                if info is not None
            ]
            if len(on_screen) == 1:
                return on_screen[0]
        return None

    def find_window_rect(self, *, window_title: str | None = None, pid: int | None = None) -> Rect | None:
        info = self.resolve_window(window_title=window_title, pid=pid)
        return info.bounds if info is not None else None

    def infer_window_from_instruction(
        self, instruction: str, *, display: Rect | None = None
    ) -> WindowInfo | None:
        """Infer the intended on-screen window when the caller omits pid/window_title.

        Prevents ultrawide center-cropping (e.g. 4096x1152 -> x=955..3141) from
        missing windows parked on the left or right third of the monitor.
        """
        lower = instruction.lower()
        windows = self._list_windows_raw()
        matched: list[tuple[int, int, WindowInfo]] = []
        non_chat: list[tuple[int, WindowInfo]] = []
        for win in windows:
            if not win.get("is_on_screen", True):
                continue
            info = self._window_from_dict(win)
            if info is None:
                continue
            z = int(win.get("z_index") or 0)
            app_low = info.app_name.lower()
            title_low = info.title.lower()
            if not any(k in app_low or k in title_low for k in ("hermes", "modesty")):
                non_chat.append((z, info))
            score = 0
            if len(title_low) >= 3 and title_low in lower:
                score = max(score, 100 + len(title_low))
            for tok in re.findall(r"[a-z0-9]{4,}", f"{title_low} {app_low}"):
                if tok in ("gnome", "window", "application", "desktop", "linux", "nousresearch"):
                    continue
                if tok in lower:
                    score = max(score, 60 + len(tok))
            if score > 0:
                matched.append((score, z, info))
        if matched:
            matched.sort(key=lambda item: (item[0], item[1]), reverse=True)
            return matched[0][2]
        if display is not None and display.w > display.h * 2.2 and non_chat:
            non_chat.sort(key=lambda item: item[0], reverse=True)
            return non_chat[0][1]
        return None

    def window_for_point(self, x: int, y: int) -> WindowInfo | None:
        hits: list[tuple[int, WindowInfo]] = []
        for win in self._list_windows_raw():
            if not win.get("is_on_screen", True):
                continue
            info = self._window_from_dict(win)
            if info is None:
                continue
            b = info.bounds
            if b.x <= x < b.x + b.w and b.y <= y < b.y + b.h:
                hits.append((int(win.get("z_index") or 0), info))
        if not hits:
            return None
        hits.sort(key=lambda item: item[0])
        return hits[-1][1]

    def prime_window_context(self, win: WindowInfo, force: bool = False) -> None:
        key = (win.pid, win.window_id or 0)
        now = time.monotonic()
        if not force and key in self._window_context_primed and now - self._window_context_primed[key] < 10.0:
            return
        args: dict[str, Any] = {
            "pid": win.pid,
            "include_accessibility_tree": False,
            "screenshot_out_file": self.tmp_path,
            "session": self.session_label,
        }
        if win.window_id is not None:
            args["window_id"] = win.window_id
        self._call_cua("get_window_state", args, timeout=10.0)
        self._window_context_primed[key] = time.monotonic()

    def get_window_state(
        self,
        *,
        pid: int,
        window_id: int | None = None,
        max_elements: int = 250,
        timeout_ms: int = 700,
        query: str | None = None,
    ) -> tuple[dict[str, Any], float]:
        args: dict[str, Any] = {
            "pid": pid,
            "include_screenshot": False,
            "tree_format": "elements",
            "max_elements": max(1, min(int(max_elements), 1000)),
            "timeout_ms": max(50, min(int(timeout_ms), 5000)),
            "session": self.session_label,
        }
        if window_id is not None:
            args["window_id"] = window_id
        if query:
            args["query"] = query
        t0 = time.perf_counter()
        data = self._call_cua("get_window_state", args, timeout=10.0)
        elapsed_ms = (time.perf_counter() - t0) * 1000.0
        return data, elapsed_ms

    def click(
        self,
        *,
        pid: int | None = None,
        window_id: int | None = None,
        x: int | None = None,
        y: int | None = None,
        element_token: str | None = None,
        scope: str | None = None,
        button: str = "left",
        count: int = 1,
        delivery_mode: str = "background",
        capture_id: str | None = None,
    ) -> tuple[dict[str, Any], float]:
        args: dict[str, Any] = {
            "button": button,
            "count": max(1, min(int(count), 3)),
            "delivery_mode": delivery_mode,
            "session": self.session_label,
        }
        if element_token:
            args["element_token"] = element_token
        else:
            if scope:
                args["scope"] = scope
            if pid is not None:
                args["pid"] = pid
            if window_id is not None:
                args["window_id"] = window_id
            if capture_id:
                args["capture_id"] = capture_id
            if x is not None:
                args["x"] = int(x)
            if y is not None:
                args["y"] = int(y)
        t0 = time.perf_counter()
        data = self._call_cua("click", args, timeout=10.0)
        elapsed_ms = (time.perf_counter() - t0) * 1000.0
        return data, elapsed_ms

    def bring_to_front(self, *, pid: int, window_id: int | None = None) -> tuple[dict[str, Any], float]:
        args: dict[str, Any] = {"pid": int(pid)}
        if window_id is not None:
            args["window_id"] = int(window_id)
        t0 = time.perf_counter()
        data = self._call_cua("bring_to_front", args, timeout=6.0)
        return data, (time.perf_counter() - t0) * 1000.0

    def type_text(
        self,
        *,
        text: str,
        pid: int | None = None,
        window_id: int | None = None,
        delivery_mode: str = "background",
    ) -> tuple[dict[str, Any], float]:
        args: dict[str, Any] = {"text": text, "delivery_mode": delivery_mode, "session": self.session_label}
        if pid is not None:
            args["pid"] = pid
        if window_id is not None:
            args["window_id"] = window_id
        t0 = time.perf_counter()
        data = self._call_cua("type_text", args, timeout=10.0)
        return data, (time.perf_counter() - t0) * 1000.0

    def press_key(
        self,
        *,
        key: str,
        modifiers: list[str] | None = None,
        pid: int | None = None,
        window_id: int | None = None,
        delivery_mode: str = "background",
    ) -> tuple[dict[str, Any], float]:
        args: dict[str, Any] = {"key": key, "delivery_mode": delivery_mode, "session": self.session_label}
        if modifiers:
            args["modifiers"] = modifiers
        if pid is not None:
            args["pid"] = pid
        if window_id is not None:
            args["window_id"] = window_id
        t0 = time.perf_counter()
        data = self._call_cua("press_key", args, timeout=10.0)
        return data, (time.perf_counter() - t0) * 1000.0

    def hotkey(
        self,
        *,
        keys: list[str],
        pid: int | None = None,
        window_id: int | None = None,
        delivery_mode: str = "background",
    ) -> tuple[dict[str, Any], float]:
        args: dict[str, Any] = {"keys": keys, "delivery_mode": delivery_mode, "session": self.session_label}
        if pid is not None:
            args["pid"] = pid
        if window_id is not None:
            args["window_id"] = window_id
        t0 = time.perf_counter()
        data = self._call_cua("hotkey", args, timeout=10.0)
        return data, (time.perf_counter() - t0) * 1000.0

    def capture_full_image(self) -> tuple[Image.Image, float]:
        t0 = time.perf_counter()
        self._call_cua("get_desktop_state", {"screenshot_out_file": self.tmp_path})
        with Image.open(self.tmp_path) as im:
            rgb = im.convert("RGB")
        elapsed_ms = (time.perf_counter() - t0) * 1000.0
        return rgb, elapsed_ms

    def capture_rect_image(self, rect: Rect) -> tuple[Image.Image, float]:
        rgb, cap_ms = self.capture_full_image()
        box = (
            max(0, rect.x),
            max(0, rect.y),
            min(rgb.width, rect.x + rect.w),
            min(rgb.height, rect.y + rect.h),
        )
        return rgb.crop(box), cap_ms

    def capture_rect_jpeg(self, rect: Rect) -> tuple[bytes, float]:
        cropped, cap_ms = self.capture_rect_image(rect)
        t0 = time.perf_counter()
        buf = io.BytesIO()
        cropped.save(buf, format="JPEG", quality=JPEG_QUALITY)
        enc_ms = (time.perf_counter() - t0) * 1000.0
        return buf.getvalue(), cap_ms + enc_ms


# ---------------------------------------------------------------------------
# Dexter StepPlayer / MousePolicy (exact protocol v106 semantics)
# ---------------------------------------------------------------------------

class MousePolicy:
    def __init__(self, play: dict[str, Any]) -> None:
        self.button_threshold = float(play["button_threshold"])
        self.cursor_deadzone = float(play["cursor_deadzone"])
        self.scroll_threshold = float(play["scroll_threshold"])
        self.scroll_gain = float(play["scroll_gain"])
        self.left_down = False
        self.right_down = False
        self.scroll_accumulator = 0.0
        self.unreported_scroll = 0.0
        self.held_norm: tuple[float, float] | None = None

    def advance_cursor(self, x_norm: float, y_norm: float) -> tuple[float, float]:
        if self.cursor_deadzone == 0.0 or self.held_norm is None:
            self.held_norm = (x_norm, y_norm)
            return self.held_norm
        dx = x_norm - self.held_norm[0]
        dy = y_norm - self.held_norm[1]
        if dx * dx + dy * dy >= self.cursor_deadzone * self.cursor_deadzone:
            self.held_norm = (x_norm, y_norm)
        return self.held_norm

    def decide(self, row: list[float], rect: Rect) -> tuple[ScreenPoint, bool, bool, int, bool]:
        x_norm, y_norm = self.advance_cursor(float(row[0]), float(row[1]))
        want_left = float(row[2]) > self.button_threshold
        want_right = float(row[3]) > self.button_threshold
        raw_scroll = float(row[4])
        scroll = raw_scroll if abs(raw_scroll) >= self.scroll_threshold else 0.0

        released = (self.left_down and not want_left) or (self.right_down and not want_right)
        self.left_down = want_left
        self.right_down = want_right

        self.scroll_accumulator += scroll * self.scroll_gain
        scroll_ticks = math.trunc(self.scroll_accumulator)
        self.scroll_accumulator -= scroll_ticks
        if abs(scroll) >= abs(self.unreported_scroll):
            self.unreported_scroll = scroll

        pos = norm_to_screen(x_norm, y_norm, rect)
        return pos, want_left, want_right, scroll_ticks, released

    def take_scroll(self) -> float:
        s, self.unreported_scroll = self.unreported_scroll, 0.0
        return s


# ---------------------------------------------------------------------------
# Persistent Dexter-1 WebSocket client
# ---------------------------------------------------------------------------

class DexterClient:
    def __init__(self, url: str, key: str | None = None) -> None:
        self.url = url
        self.key = key
        self.lock = threading.Lock()
        self.ws: websockets.sync.client.ClientConnection | None = None
        self.server_config: dict[str, Any] | None = None
        self.current_view: tuple[Rect, Rect] | None = None
        self.warmed_sizes: set[tuple[int, int]] = set()

    def _platform_name(self) -> str:
        # Dexter server protocol enum accepts "linux" or "macos".
        return "macos" if platform.system() == "Darwin" else "linux"

    def close(self) -> None:
        if self.ws is not None:
            try:
                self.ws.close()
            except Exception:
                pass
        self.ws = None
        self.server_config = None
        self.current_view = None
        self.warmed_sizes.clear()

    def ensure_connected(self) -> dict[str, Any]:
        if self.ws is not None and self.server_config is not None:
            try:
                self.ws.send(msgpack.packb({"type": "keepalive"}))
                return self.server_config
            except Exception:
                self.close()

        headers = None if not self.key else {"Authorization": f"Bearer {self.key}"}
        ws = websockets.sync.client.connect(
            self.url,
            compression=None,
            open_timeout=5.0,
            additional_headers=headers,
        )
        try:
            ws.socket.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        except OSError:
            pass
        ws.send(
            msgpack.packb(
                {
                    "type": "config",
                    "protocol_version": PROTOCOL_VERSION,
                    "package_version": PACKAGE_VERSION,
                    "platform": self._platform_name(),
                    "features": [],
                }
            )
        )
        raw = ws.recv(timeout=5.0)
        cfg = msgpack.unpackb(raw, raw=False)
        if not isinstance(cfg, dict) or cfg.get("type") != "server_config":
            ws.close()
            raise RuntimeError(f"Unexpected Dexter handshake reply: {cfg!r}")
        self.ws = ws
        self.server_config = cfg
        self.current_view = None
        self.warmed_sizes.clear()
        return cfg

    def _recv_until(self, expected_types: set[str], timeout_s: float) -> dict[str, Any]:
        assert self.ws is not None
        deadline = time.monotonic() + timeout_s
        while True:
            rem = deadline - time.monotonic()
            if rem <= 0:
                raise TimeoutError(f"Timed out waiting for {sorted(expected_types)}")
            try:
                raw = self.ws.recv(timeout=min(rem, 1.0))
            except TimeoutError:
                continue
            msg = msgpack.unpackb(raw, raw=False)
            mtype = msg.get("type")
            if mtype == "obs_ack":
                continue
            if mtype in expected_types:
                return msg

    def set_view_and_warmup(
        self,
        display: Rect,
        wanted: Rect,
        jpeg_provider: Any,
    ) -> Rect:
        assert self.ws is not None
        if self.current_view is not None and self.current_view[0] == wanted:
            return self.current_view[1]

        self.ws.send(
            msgpack.packb(
                {
                    "type": "view",
                    "display": display.to_map(),
                    "wanted": wanted.to_map(),
                }
            )
        )
        reply = self._recv_until({"view_set", "view_refused"}, timeout_s=5.0)
        if reply.get("type") == "view_refused":
            raise RuntimeError(f"Dexter refused view: {reply.get('reason')}")
        capture = Rect.from_map(reply["capture"])
        size = (capture.w, capture.h)
        if size not in self.warmed_sizes:
            jpeg, _ = jpeg_provider(capture)
            self.ws.send(msgpack.packb({"type": "warmup", "frame": jpeg}))
            self._recv_until({"warmup_done"}, timeout_s=30.0)
            self.warmed_sizes.add(size)
        self.current_view = (wanted, capture)
        return capture

    def run_episode(
        self,
        *,
        instruction: str,
        display: Rect,
        wanted: Rect,
        mouse: MouseBackend,
        jpeg_provider: Any,
        end_rule: str = "release",
        timeout_s: float = DEFAULT_TIMEOUT_S,
        max_steps: int | None = None,
        static_jpeg: bytes | None = None,
        safety_monitor: SafetyMonitor | None = None,
    ) -> dict[str, Any]:
        with self.lock:
            return self._run_episode_locked(
                instruction=instruction,
                display=display,
                wanted=wanted,
                mouse=mouse,
                jpeg_provider=jpeg_provider,
                end_rule=end_rule,
                timeout_s=timeout_s,
                max_steps=max_steps,
                static_jpeg=static_jpeg,
                safety_monitor=safety_monitor,
            )

    def _run_episode_locked(
        self,
        *,
        instruction: str,
        display: Rect,
        wanted: Rect,
        mouse: MouseBackend,
        jpeg_provider: Any,
        end_rule: str,
        timeout_s: float,
        max_steps: int | None,
        static_jpeg: bytes | None,
        safety_monitor: SafetyMonitor | None = None,
    ) -> dict[str, Any]:
        cfg = self.ensure_connected()
        assert self.ws is not None
        capture = self.set_view_and_warmup(display, wanted, jpeg_provider)

        control_hz = int(cfg["control_hz"])
        frame_dt = 1.0 / control_hz
        policy = MousePolicy(cfg["play"])
        session_id = uuid.uuid4().hex[:24]

        obs_ms_total = 0.0
        inf_ms_total = 0.0
        disp_ms_total = 0.0
        model_calls = 0
        outcome = "timed_out"
        last_step_status = "none"
        last_pos = mouse.position()
        click_performed = False
        click_button: str | None = None
        click_pos: ScreenPoint | None = None
        scroll_total = 0
        abort_reason: str | None = None
        drag_performed = False
        drag_from: ScreenPoint | None = None
        drag_to: ScreenPoint | None = None
        clicks: list[dict[str, Any]] = []
        left_press_pos: ScreenPoint | None = None

        self.ws.send(msgpack.packb({"type": "session_begin", "session_id": session_id}))
        self._recv_until({"session_ready"}, timeout_s=5.0)
        self.ws.send(
            msgpack.packb(
                {
                    "type": "instruction",
                    "session_id": session_id,
                    "text": instruction,
                    "frame_id": 0,
                }
            )
        )

        started = time.monotonic()
        deadline = started + max(1.0, min(timeout_s, MAX_TIMEOUT_S))
        frame_id = 0

        try:
            while time.monotonic() < deadline:
                if max_steps is not None and model_calls >= max_steps:
                    outcome = "max_steps"
                    break

                if safety_monitor is not None:
                    reason = safety_monitor.poll()
                    if reason:
                        outcome = "aborted_user_input"
                        abort_reason = reason
                        break

                # 1. Capture observation
                if static_jpeg is not None:
                    jpeg = static_jpeg
                else:
                    jpeg, cap_ms = jpeg_provider(capture)
                    obs_ms_total += cap_ms

                cur_pos = mouse.position()
                x_norm, y_norm = screen_to_norm(cur_pos, capture)
                state = [
                    x_norm,
                    y_norm,
                    float(policy.left_down),
                    float(policy.right_down),
                    policy.take_scroll(),
                ]
                t_rel = time.monotonic() - started

                self.ws.send(
                    msgpack.packb(
                        {
                            "type": "obs",
                            "session_id": session_id,
                            "frame": jpeg,
                            "state": state,
                            "frame_id": frame_id,
                            "t": t_rel,
                            "request": True,
                        }
                    )
                )
                frame_id += 1

                # 2. Wait for model actions chunk
                actions = self._recv_until({"actions"}, timeout_s=min(5.0, max(0.5, deadline - time.monotonic())))
                model_calls += 1
                inf_ms_total += float(actions.get("inference_ms", 0.0))
                step_status = str(actions.get("step_status") or "none")
                last_step_status = step_status
                rows = actions.get("rows") or []

                # 3. Play action rows
                released_now = False
                for row in rows:
                    if safety_monitor is not None:
                        reason = safety_monitor.poll()
                        if reason:
                            outcome = "aborted_user_input"
                            abort_reason = reason
                            break
                    t_d0 = time.perf_counter()
                    prev_left = policy.left_down
                    prev_right = policy.right_down
                    pos, left_down, right_down, scroll_ticks, released = policy.decide(row, capture)
                    now_ts = time.monotonic()
                    if left_down and not prev_left:
                        left_press_pos = pos
                    if left_down and left_press_pos is not None:
                        if abs(pos.x - left_press_pos.x) > 8 or abs(pos.y - left_press_pos.y) > 8:
                            if not drag_performed:
                                drag_performed = True
                                drag_from = left_press_pos
                            drag_to = pos
                    if prev_left and not left_down:
                        if left_press_pos is not None and not drag_performed:
                            clicks.append({"t": now_ts, "button": "left", "x": left_press_pos.x, "y": left_press_pos.y})
                        left_press_pos = None
                    if right_down and not prev_right:
                        clicks.append({"t": now_ts, "button": "right", "x": pos.x, "y": pos.y})
                    if left_down and not click_performed:
                        click_performed = True
                        click_button = "left"
                        click_pos = pos
                    elif right_down and not click_performed:
                        click_performed = True
                        click_button = "right"
                        click_pos = pos
                    scroll_total += scroll_ticks
                    mouse.apply(pos, left_down, right_down, scroll_ticks)
                    disp_ms_total += (time.perf_counter() - t_d0) * 1000.0
                    last_pos = pos
                    if safety_monitor is not None:
                        safety_monitor.note_commanded(pos)

                    if released:
                        released_now = True
                        if end_rule == "release":
                            outcome = "released"
                            break
                    # Pace real mouse playback near control_hz; dry-run runs at full speed.
                    if static_jpeg is None:
                        time.sleep(frame_dt)

                if outcome == "aborted_user_input":
                    break
                if released_now and end_rule == "release":
                    break
                if step_status == "complete":
                    outcome = "complete"
                    break
                if step_status == "impossible":
                    outcome = "impossible"
                    break
        except (websockets.exceptions.ConnectionClosed, OSError, TimeoutError) as err:
            self.close()
            raise RuntimeError(f"Dexter session interrupted: {err}") from err
        finally:
            try:
                mouse.release_all()
            except Exception:
                pass
            if self.ws is not None:
                try:
                    self.ws.send(msgpack.packb({"type": "session_end", "session_id": session_id}))
                    self._recv_until({"session_ended"}, timeout_s=3.0)
                except Exception:
                    self.close()

        return {
            "outcome": outcome,
            "step_status": last_step_status,
            "model": cfg.get("model", "dexter-1-0.8b"),
            "control_hz": control_hz,
            "capture": capture.to_map(),
            "model_calls": model_calls,
            "elapsed_s": round(time.monotonic() - started, 3),
            "final_x": last_pos.x,
            "final_y": last_pos.y,
            "click_performed": click_performed,
            "click_button": click_button,
            "click_x": click_pos.x if click_pos else None,
            "click_y": click_pos.y if click_pos else None,
            "click_count": len(clicks) if len(clicks) > 0 else (1 if click_performed else 0),
            "clicks": [
                {"button": c["button"], "x": c["x"], "y": c["y"]} for c in clicks
            ],
            "drag_performed": drag_performed,
            "drag_from_x": drag_from.x if drag_from else None,
            "drag_from_y": drag_from.y if drag_from else None,
            "drag_to_x": drag_to.x if drag_to else None,
            "drag_to_y": drag_to.y if drag_to else None,
            "abort_reason": abort_reason,
            "scroll_ticks": scroll_total,
            "timings": {
                "observation_ms": round(obs_ms_total, 3),
                "inference_ms": round(inf_ms_total, 3),
                "dispatch_ms": round(disp_ms_total, 3),
            },
        }


# ---------------------------------------------------------------------------
# MCP Tool definitions & handlers
# ---------------------------------------------------------------------------

TOOLS = [
    {
        "name": "cua_pointer_status",
        "description": (
            "Check local Dexter-1-0.8B GUI pointer server health, model info, display geometry, "
            "warmed capture sizes, and input backend. Read-only."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {},
            "additionalProperties": False,
        },
        "annotations": {"readOnlyHint": True},
    },
    {
        "name": "cua_pointer_ground",
        "description": (
            "Read-only neural visual grounding via Dexter-1-0.8B. Predicts exact screen (x, y) "
            "coordinates and intended pointer action for a natural-language UI target (button, "
            "icon, canvas element, tab) using a virtual cursor with ZERO real mouse movement or clicks."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "instruction": {
                    "type": "string",
                    "description": "Natural-language target instruction, e.g. 'Click the Save button'.",
                },
                "view": {
                    "type": "object",
                    "description": "Optional screen region {x, y, w, h} to focus Dexter on.",
                    "properties": {
                        "x": {"type": "integer"},
                        "y": {"type": "integer"},
                        "w": {"type": "integer"},
                        "h": {"type": "integer"},
                    },
                    "required": ["x", "y", "w", "h"],
                },
                "window_title": {
                    "type": "string",
                    "description": "Optional window title/app substring to focus Dexter on.",
                },
                "pid": {
                    "type": "integer",
                    "description": "Optional window PID to focus Dexter on.",
                },
                "max_steps": {
                    "type": "integer",
                    "description": "Max virtual grounding steps (default 8, max 20).",
                },
            },
            "required": ["instruction"],
            "additionalProperties": False,
        },
        "annotations": {"readOnlyHint": True},
    },
    {
        "name": "cua_pointer_act",
        "description": (
            "Closed-loop GUI mouse control with accessibility-first targeting and Dexter-1-0.8B neural "
            "fallback. For click/double-click/right-click it first queries the target window's AT-SPI/UIA "
            "accessibility tree (fast exact bounds) when a window is known or unambiguous; if no actionable "
            "element matches it falls back to Dexter-1-0.8B visual grounding. Default delivery='auto' clicks "
            "in the background via cua-driver without stealing focus or moving your real cursor, falling back "
            "to foreground only when the app rejects background input. Supports drag, scroll, and hover via "
            "safe cursor playback with pointer-move pause and double-Esc kill switch. Returns outcome, "
            "coordinates, post-action screenshot, and 6-clock _meta.cua_timings."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "instruction": {
                    "type": "string",
                    "description": "Natural-language pointer action, e.g. 'Click the Save button' or 'Double-click the archive folder'.",
                },
                "target_text": {
                    "type": "string",
                    "description": "Optional explicit accessible label/name to match for accessibility-first clicks.",
                },
                "strategy": {
                    "type": "string",
                    "enum": ["auto", "ax", "dexter"],
                    "description": "'auto' (default): accessibility tree first for clicks, then Dexter fallback; 'ax': force accessibility only; 'dexter': skip accessibility and use Dexter vision.",
                },
                "delivery": {
                    "type": "string",
                    "enum": ["auto", "background", "foreground", "cursor"],
                    "description": "'auto' (default): cua-driver background click without moving the real cursor (foreground fallback if refused; cursor replay for drag/scroll); 'background': require background; 'foreground': brief focus swap; 'cursor': XTest/user32 physical cursor playback.",
                },
                "safety": {
                    "type": "boolean",
                    "description": "Pause/abort on user pointer movement or double-Esc kill switch (default true).",
                },
                "view": {
                    "type": "object",
                    "description": "Optional screen region {x, y, w, h} to focus Dexter on.",
                    "properties": {
                        "x": {"type": "integer"},
                        "y": {"type": "integer"},
                        "w": {"type": "integer"},
                        "h": {"type": "integer"},
                    },
                    "required": ["x", "y", "w", "h"],
                },
                "window_title": {
                    "type": "string",
                    "description": "Optional window title/app substring to target.",
                },
                "pid": {
                    "type": "integer",
                    "description": "Optional window PID to target.",
                },
                "ax_timeout_ms": {
                    "type": "integer",
                    "description": "AT-SPI/UIA tree walk budget in ms (default 700, max 2000).",
                },
                "end": {
                    "type": "string",
                    "enum": ["release", "status"],
                    "description": "'release' stops after first click/drag release (default); 'status' plays until complete/impossible (use for hover, double-click, or scroll).",
                },
                "timeout_s": {
                    "type": "number",
                    "description": "Max seconds to run (default 12.0, max 30.0).",
                },
                "return_image": {
                    "type": "boolean",
                    "description": "Return a post-action JPEG screenshot for visual verification (default true).",
                },
                "verify": {
                    "type": "boolean",
                    "description": "Compute fast before/after pixel-diff on the target window/region and report visual_diff.changed (default true).",
                },
            },
            "required": ["instruction"],
            "additionalProperties": False,
        },
        "annotations": {"readOnlyHint": False},
    },
    {
        "name": "cua_pointer_run_steps",
        "description": (
            "Execute a batch of up to 30 GUI steps in ONE tool call (clicks, double-clicks, right-clicks, "
            "type_text, press_key, hotkey, sleep) using accessibility-first targeting with Dexter-1-0.8B visual "
            "fallback and topmost modal/dialog targeting. Stops immediately on error or user pointer takeover, "
            "verifies net visual change with before/after pixel-diff, and returns aggregated 6-clock _meta.cua_timings."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "steps": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": 30,
                    "description": "Ordered list of GUI steps to run.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "action": {
                                "type": "string",
                                "enum": ["act", "click", "double_click", "right_click", "bring_to_front", "type_text", "press_key", "hotkey", "sleep"],
                                "description": "Step action type (default 'act' when instruction is given).",
                            },
                            "instruction": {"type": "string"},
                            "target_text": {"type": "string"},
                            "strategy": {"type": "string", "enum": ["auto", "ax", "dexter"]},
                            "delivery": {"type": "string", "enum": ["auto", "background", "foreground", "cursor"]},
                            "text": {"type": "string", "description": "Text for type_text."},
                            "key": {"type": "string", "description": "Key name for press_key."},
                            "modifiers": {"type": "array", "items": {"type": "string"}},
                            "keys": {"type": "array", "items": {"type": "string"}, "description": "Keys for hotkey."},
                            "ms": {"type": "integer", "description": "Milliseconds for sleep (max 5000)."},
                        },
                    },
                },
                "pid": {"type": "integer", "description": "Optional default window PID for all steps."},
                "window_title": {"type": "string", "description": "Optional default window title/app substring."},
                "view": {
                    "type": "object",
                    "properties": {
                        "x": {"type": "integer"},
                        "y": {"type": "integer"},
                        "w": {"type": "integer"},
                        "h": {"type": "integer"},
                    },
                    "required": ["x", "y", "w", "h"],
                },
                "delivery": {"type": "string", "enum": ["auto", "background", "foreground", "cursor"]},
                "strategy": {"type": "string", "enum": ["auto", "ax", "dexter"]},
                "delay_ms": {"type": "integer", "description": "Pause between steps in ms (default 80, max 2000)."},
                "stop_on_error": {"type": "boolean", "description": "Stop batch on first failed step (default true)."},
                "verify_each": {"type": "boolean", "description": "Compute before/after pixel-diff on every step (default false)."},
                "verify_final": {"type": "boolean", "description": "Compute net before/after pixel-diff across the whole batch (default true)."},
                "return_image": {"type": "boolean", "description": "Attach one post-batch JPEG screenshot (default true)."},
                "safety": {"type": "boolean", "description": "Pause/abort on user pointer movement or double-Esc kill switch (default true)."},
            },
            "required": ["steps"],
            "additionalProperties": False,
        },
        "annotations": {"readOnlyHint": False},
    },
]


class DexterMcpRuntime:
    def __init__(self) -> None:
        self.ws_url = os.environ.get("DEXTER_SERVER_URL", DEFAULT_WS_URL).strip() or DEFAULT_WS_URL
        self.api_key = os.environ.get("DEXTER_API_KEY") or os.environ.get("DEXTER_SERVER_KEY") or None
        self.client = DexterClient(self.ws_url, self.api_key)
        self.capture = CuaScreenCapture()
        self._mouse: MouseBackend | None = None
        self._bg_pointer_unsupported: dict[tuple[int, int], float] = {}

    def _bg_pointer_blocked(self, win: WindowInfo) -> bool:
        key = (win.pid, win.window_id or 0)
        ts = self._bg_pointer_unsupported.get(key)
        return ts is not None and (time.monotonic() - ts) < 60.0

    def _mark_bg_pointer_blocked(self, win: WindowInfo) -> None:
        self._bg_pointer_unsupported[(win.pid, win.window_id or 0)] = time.monotonic()

    def mouse(self) -> MouseBackend:
        if self._mouse is None:
            self._mouse = create_mouse_backend()
        return self._mouse

    def resolve_wanted_rect(
        self,
        display: Rect,
        view: dict[str, Any] | None,
        window_title: str | None,
        pid: int | None,
        instruction: str | None = None,
    ) -> Rect:
        if isinstance(view, dict):
            return Rect.from_map(view).clamp_inside(display)
        if window_title or pid is not None:
            found = self.capture.find_window_rect(window_title=window_title, pid=pid)
            if found is None:
                raise RuntimeError(f"Window not found (window_title={window_title!r}, pid={pid!r})")
            return found.clamp_inside(display)
        if instruction:
            inferred = self.capture.infer_window_from_instruction(instruction, display=display)
            if inferred is not None:
                return inferred.bounds.clamp_inside(display)
        return display

    def handle_status(self, _args: dict[str, Any]) -> dict[str, Any]:
        t0 = time.perf_counter()
        with self.client.lock:
            cfg = self.client.ensure_connected()
            warmed = sorted(list(self.client.warmed_sizes))
        display = self.capture.display_rect()
        cursor = self.capture.cursor_position()
        try:
            mouse_name = self.mouse().name
        except Exception as err:
            mouse_name = f"unavailable ({err})"
        payload = {
            "status": "ok",
            "server_url": self.ws_url,
            "model": cfg.get("model", "dexter-1-0.8b"),
            "control_hz": cfg.get("control_hz"),
            "protocol_version": cfg.get("protocol_version"),
            "display": display.to_map(),
            "cursor": {"x": cursor.x, "y": cursor.y},
            "mouse_backend": mouse_name,
            "capture_backend": self.capture.transport_mode,
            "warmed_sizes": warmed,
        }
        elapsed_ms = round((time.perf_counter() - t0) * 1000.0, 3)
        return {
            "content": [{"type": "text", "text": json.dumps(payload, indent=2)}],
            "_meta": {"cua_timings": {"observation_ms": elapsed_ms}},
        }

    def handle_ground(self, args: dict[str, Any]) -> dict[str, Any]:
        instruction = str(args.get("instruction") or "").strip()
        if not instruction:
            raise ValueError("instruction must be non-empty")
        max_steps = max(1, min(int(args.get("max_steps") or 8), 20))
        display = self.capture.display_rect()
        wanted = self.resolve_wanted_rect(
            display, args.get("view"), args.get("window_title"), args.get("pid"), instruction=instruction
        )

        # Capture once and run virtual-cursor dry-run for fast read-only grounding.
        with self.client.lock:
            self.client.ensure_connected()
            capture = self.client.set_view_and_warmup(display, wanted, self.capture.capture_rect_jpeg)

        static_jpeg, cap_ms = self.capture.capture_rect_jpeg(capture)
        start_pt = ScreenPoint(capture.x + capture.w // 2, capture.y + capture.h // 2)
        vmouse = VirtualMouse(start_pt)

        res = self.client.run_episode(
            instruction=instruction,
            display=display,
            wanted=wanted,
            mouse=vmouse,
            jpeg_provider=self.capture.capture_rect_jpeg,
            end_rule="release",
            timeout_s=10.0,
            max_steps=max_steps,
            static_jpeg=static_jpeg,
        )
        target_x = res["click_x"] if res["click_x"] is not None else res["final_x"]
        target_y = res["click_y"] if res["click_y"] is not None else res["final_y"]
        x_norm, y_norm = screen_to_norm(ScreenPoint(target_x, target_y), capture)
        predicted_action = (
            f"{res['click_button']}_click"
            if res["click_button"]
            else ("scroll" if res["scroll_ticks"] != 0 else "move")
        )
        out = {
            "mode": "ground_dry_run",
            "instruction": instruction,
            "outcome": res["outcome"],
            "step_status": res["step_status"],
            "predicted_action": predicted_action,
            "x": target_x,
            "y": target_y,
            "x_norm": round(x_norm, 4),
            "y_norm": round(y_norm, 4),
            "capture": res["capture"],
            "model": res["model"],
            "model_calls": res["model_calls"],
            "elapsed_s": res["elapsed_s"],
        }
        timings = {
            "observation_ms": round(cap_ms, 3),
            "inference_ms": res["timings"]["inference_ms"],
            "dispatch_ms": 0.0,
        }
        return {
            "content": [{"type": "text", "text": json.dumps(out, indent=2)}],
            "_meta": {"cua_timings": timings},
        }

    def _try_accessibility_action(
        self, args: dict[str, Any], kind: str, candidates: list[str]
    ) -> tuple[dict[str, Any] | None, dict[str, Any]]:
        info: dict[str, Any] = {"attempted": False}
        if kind not in ("click", "double_click", "right_click", "triple_click"):
            info["skipped"] = f"action {kind!r} not supported by accessibility path"
            return None, info
        if not candidates:
            info["skipped"] = "no target text"
            return None, info
        info["attempted"] = True
        t0 = time.perf_counter()
        try:
            win = None
            if args.get("window_title") or args.get("pid") is not None:
                win = self.capture.resolve_window(window_title=args.get("window_title"), pid=args.get("pid"))
            elif args.get("instruction"):
                win = self.capture.infer_window_from_instruction(str(args.get("instruction")))
            if win is None:
                win = self.capture.resolve_window(window_title=args.get("window_title"), pid=args.get("pid"))
        except Exception as err:
            info["found"] = False
            info["error"] = f"window lookup failed: {err}"
            return None, info
        if win is None:
            info["found"] = False
            info["error"] = "no target window (pass pid or window_title)"
            return None, info
        info["window"] = {
            "pid": win.pid,
            "window_id": win.window_id,
            "title": win.title,
            "app_name": win.app_name,
            "bounds": win.bounds.to_map(),
        }
        timeout_ms = int(args.get("ax_timeout_ms") or 700)
        try:
            state, walk_ms = self.capture.get_window_state(
                pid=win.pid,
                window_id=win.window_id,
                max_elements=int(args.get("ax_max_elements") or 250),
                timeout_ms=timeout_ms,
            )
        except Exception as err:
            info["found"] = False
            info["error"] = f"get_window_state failed: {err}"
            return None, info
        elements = state.get("elements") or []
        info["elements"] = len(elements)
        info["walk_ms"] = round(walk_ms, 3)
        info["truncated"] = bool(state.get("truncated"))
        best = find_best_accessibility_element(elements, candidates)
        if best is None:
            info["found"] = False
            return None, info
        info["found"] = True
        info["matched"] = {"role": best.get("role"), "label": best.get("label")}
        token = best.get("element_token")
        if not token:
            info["found"] = False
            info["error"] = "matched element has no element_token"
            return None, info
        button = "right" if kind == "right_click" else "left"
        count = 3 if kind == "triple_click" else (2 if kind == "double_click" else 1)
        requested_delivery = str(args.get("delivery") or "auto")
        errors: list[str] = []
        frame = best.get("frame") if isinstance(best.get("frame"), dict) else None
        center_x: int | None = None
        center_y: int | None = None
        if isinstance(frame, dict) and all(k in frame for k in ("x", "y", "w", "h")):
            center_x = int(frame["x"] + frame["w"] / 2)
            center_y = int(frame["y"] + frame["h"] / 2)

        modes = ["foreground"] if requested_delivery == "foreground" else ["background"]
        if requested_delivery == "auto":
            modes.append("foreground")
        for mode in modes:
            try:
                click_res, click_ms = self.capture.click(
                    pid=win.pid,
                    window_id=win.window_id,
                    element_token=str(token),
                    button=button,
                    count=count,
                    delivery_mode=mode,
                )
                total_ms = (time.perf_counter() - t0) * 1000.0
                info["delivery"] = mode
                return {
                    "strategy": "accessibility",
                    "delivery": mode,
                    "outcome": "completed",
                    "step_status": "complete",
                    "model": "cua-driver-accessibility",
                    "model_calls": 0,
                    "window": info["window"],
                    "element": {
                        "role": best.get("role"),
                        "label": best.get("label"),
                        "frame": frame,
                        "element_token": token,
                    },
                    "click_performed": True,
                    "click_button": button,
                    "click_count": count,
                    "click_x": center_x,
                    "click_y": center_y,
                    "click_result": click_res,
                    "elapsed_s": round(time.perf_counter() - t0, 3),
                    "timings": {
                        "observation_ms": round(max(0.0, total_ms - click_ms), 3),
                        "inference_ms": 0.0,
                        "dispatch_ms": round(click_ms, 3),
                    },
                }, info
            except Exception as err:
                errors.append(f"{mode}: {err}")
        info["error"] = "; ".join(errors) or "click failed"
        return None, info

    def _click_window_point(
        self,
        win: WindowInfo,
        screen_x: int,
        screen_y: int,
        button: str,
        count: int,
        delivery_mode: str,
    ) -> tuple[dict[str, Any], float]:
        b = win.bounds
        if not (b.x <= screen_x < b.x + b.w and b.y <= screen_y < b.y + b.h):
            raise RuntimeError(
                f"point ({screen_x},{screen_y}) is outside window bounds {b.to_map()}"
            )
        local_x = max(0, min(screen_x - b.x, b.w - 1))
        local_y = max(0, min(screen_y - b.y, b.h - 1))
        self.capture.prime_window_context(win)
        try:
            return self.capture.click(
                pid=win.pid,
                window_id=win.window_id,
                x=local_x,
                y=local_y,
                button=button,
                count=count,
                delivery_mode=delivery_mode,
            )
        except Exception:
            self.capture.prime_window_context(win, force=True)
            return self.capture.click(
                pid=win.pid,
                window_id=win.window_id,
                x=local_x,
                y=local_y,
                button=button,
                count=count,
                delivery_mode=delivery_mode,
            )

    def _dispatch_click_via_cua(
        self,
        *,
        x: int,
        y: int,
        button: str,
        count: int,
        requested_delivery: str,
        target_window: WindowInfo | None = None,
    ) -> tuple[str | None, dict[str, Any] | None, float, list[str], WindowInfo | None]:
        errors: list[str] = []
        win = target_window
        if win is None:
            try:
                win = self.capture.resolve_window(window_title=None, pid=None)
                if win is not None:
                    b = win.bounds
                    if not (b.x <= x < b.x + b.w and b.y <= y < b.y + b.h):
                        win = None
            except Exception:
                win = None
        if win is None:
            try:
                win = self.capture.window_for_point(x, y)
            except Exception:
                win = None

        modes = ["foreground"] if requested_delivery == "foreground" else ["background"]
        if requested_delivery == "auto":
            modes.append("foreground")
        for mode in modes:
            if mode == "background":
                if win is None:
                    errors.append("background: no target window under point")
                    continue
                if self._bg_pointer_blocked(win):
                    errors.append("background(window): skipped after recent mpx pointer timeout")
                    continue
                try:
                    click_res, click_ms = self._click_window_point(win, x, y, button, count, "background")
                    return "background", click_res, click_ms, errors, win
                except Exception as err:
                    msg = str(err)
                    if "background_pointer_failed" in msg or "timed out waiting for X input slave" in msg:
                        self._mark_bg_pointer_blocked(win)
                    errors.append(f"background(window): {msg}")
            else:
                try:
                    click_res, click_ms = self.capture.click(
                        scope="desktop",
                        x=x,
                        y=y,
                        button=button,
                        count=count,
                        delivery_mode="foreground",
                    )
                    return "foreground", click_res, click_ms, errors, win
                except Exception as err:
                    errors.append(f"foreground(desktop): {err}")
                    if win is not None:
                        try:
                            click_res, click_ms = self._click_window_point(win, x, y, button, count, "foreground")
                            return "foreground", click_res, click_ms, errors, win
                        except Exception as err2:
                            errors.append(f"foreground(window): {err2}")
        return None, None, 0.0, errors, None

    def _cursor_fallback_click(self, x: int, y: int, button: str, count: int, safety_enabled: bool) -> float:
        mouse = self.mouse()
        pos = ScreenPoint(x, y)
        monitor = SafetyMonitor(
            real_position_fn=mouse.position,
            cursor_control=True,
            baseline=mouse.position(),
            enabled=safety_enabled,
        )
        t0 = time.perf_counter()
        if monitor.poll():
            raise RuntimeError("aborted by user input before cursor fallback click")
        mouse.apply(pos, False, False, 0)
        monitor.note_commanded(pos)
        for _ in range(max(1, count)):
            mouse.apply(pos, button == "left", button == "right", 0)
            time.sleep(0.03)
            mouse.apply(pos, False, False, 0)
            time.sleep(0.05)
        mouse.release_all()
        return (time.perf_counter() - t0) * 1000.0

    def _build_action_response(
        self,
        payload: dict[str, Any],
        args: dict[str, Any],
        feedback_ms: float | None = None,
        before_image: Image.Image | None = None,
    ) -> dict[str, Any]:
        return_image = bool(args.get("return_image", True))
        verify = bool(args.get("verify", True))
        timings = dict(payload.get("timings") or {})
        post_jpeg: bytes | None = None

        if return_image or (verify and before_image is not None):
            display = self.capture.display_rect()
            wanted = self.resolve_wanted_rect(
                display,
                args.get("view"),
                args.get("window_title"),
                args.get("pid"),
                instruction=payload.get("instruction") or args.get("instruction"),
            )
            post_img, fb_ms = self.capture.capture_rect_image(wanted)
            timings["feedback_ms"] = round(fb_ms, 3)
            if verify and before_image is not None:
                payload["visual_diff"] = visual_diff_images(before_image, post_img)
            if return_image:
                buf = io.BytesIO()
                post_img.save(buf, format="JPEG", quality=JPEG_QUALITY)
                post_jpeg = buf.getvalue()
        elif feedback_ms is not None:
            timings["feedback_ms"] = round(feedback_ms, 3)

        blocks: list[dict[str, Any]] = [{"type": "text", "text": json.dumps(payload, indent=2)}]
        if post_jpeg is not None:
            blocks.append(
                {
                    "type": "image",
                    "data": base64.b64encode(post_jpeg).decode("ascii"),
                    "mimeType": "image/jpeg",
                }
            )
        return {"content": blocks, "_meta": {"cua_timings": timings}}

    def handle_act(self, args: dict[str, Any]) -> dict[str, Any]:
        instruction = str(args.get("instruction") or "").strip()
        if not instruction:
            raise ValueError("instruction must be non-empty")
        end_rule = str(args.get("end") or "release")
        if end_rule not in ("release", "status"):
            raise ValueError("end must be 'release' or 'status'")
        strategy = str(args.get("strategy") or "auto")
        if strategy not in ("auto", "ax", "dexter"):
            raise ValueError("strategy must be 'auto', 'ax', or 'dexter'")
        delivery = str(args.get("delivery") or "auto")
        if delivery not in ("auto", "background", "foreground", "cursor"):
            raise ValueError("delivery must be 'auto', 'background', 'foreground', or 'cursor'")
        safety_enabled = bool(args.get("safety", True))
        verify = bool(args.get("verify", True))
        timeout_s = float(args.get("timeout_s") or DEFAULT_TIMEOUT_S)
        kind, candidates = parse_instruction_intent(instruction, args.get("target_text"))

        before_img: Image.Image | None = None
        if verify:
            try:
                disp0 = self.capture.display_rect()
                want0 = self.resolve_wanted_rect(
                    disp0, args.get("view"), args.get("window_title"), args.get("pid"), instruction=instruction
                )
                before_img, _ = self.capture.capture_rect_image(want0)
            except Exception:
                before_img = None

        ax_attempt: dict[str, Any] = {"attempted": False}
        if strategy in ("auto", "ax") and delivery != "cursor":
            ax_payload, ax_attempt = self._try_accessibility_action(args, kind, candidates)
            if ax_payload is not None:
                ax_payload["instruction"] = instruction
                ax_payload["action_intent"] = kind
                ax_payload["ax_attempt"] = ax_attempt
                return self._build_action_response(ax_payload, args, before_image=before_img)
            if strategy == "ax":
                raise RuntimeError(
                    f"accessibility action failed: {ax_attempt.get('error') or ax_attempt.get('skipped') or 'no matching element'}"
                )

        display = self.capture.display_rect()
        wanted = self.resolve_wanted_rect(
            display, args.get("view"), args.get("window_title"), args.get("pid"), instruction=instruction
        )
        # Before Dexter vision runs, raise the target window via cua-driver's bring_to_front
        # so an occluded window is actually visible in the screenshot (Mutter ignores xdotool).
        try:
            vis_win = None
            if args.get("window_title") or args.get("pid") is not None:
                vis_win = self.capture.resolve_window(window_title=args.get("window_title"), pid=args.get("pid"))
            elif instruction:
                vis_win = self.capture.infer_window_from_instruction(instruction, display=display)
            if vis_win is not None:
                self.capture.bring_to_front(pid=vis_win.pid, window_id=vis_win.window_id)
                time.sleep(0.06)
        except Exception:
            pass

        if delivery == "cursor":
            mouse_backend = self.mouse()
            baseline = mouse_backend.position()
            monitor = SafetyMonitor(
                real_position_fn=mouse_backend.position,
                cursor_control=True,
                baseline=baseline,
                enabled=safety_enabled,
            )
            res = self.client.run_episode(
                instruction=instruction,
                display=display,
                wanted=wanted,
                mouse=mouse_backend,
                jpeg_provider=self.capture.capture_rect_jpeg,
                end_rule=end_rule,
                timeout_s=timeout_s,
                safety_monitor=monitor,
            )
            payload = dict(res)
            payload["instruction"] = instruction
            payload["action_intent"] = kind
            payload["strategy"] = "dexter_cursor"
            payload["delivery"] = "cursor"
            payload["ax_attempt"] = ax_attempt
            return self._build_action_response(payload, args)

        # Background / foreground / auto: run Dexter with a virtual cursor first so
        # no real pointer or button is touched until the action is known.
        real_mouse = self.mouse()
        baseline_cursor = self.capture.cursor_position()
        vmouse = VirtualMouse(baseline_cursor)
        monitor = SafetyMonitor(
            real_position_fn=real_mouse.position,
            cursor_control=False,
            baseline=baseline_cursor,
            enabled=safety_enabled,
        )
        res = self.client.run_episode(
            instruction=instruction,
            display=display,
            wanted=wanted,
            mouse=vmouse,
            jpeg_provider=self.capture.capture_rect_jpeg,
            end_rule=end_rule,
            timeout_s=timeout_s,
            safety_monitor=monitor,
        )
        payload = dict(res)
        payload["instruction"] = instruction
        payload["action_intent"] = kind
        payload["ax_attempt"] = ax_attempt

        if res["outcome"] == "aborted_user_input":
            payload["strategy"] = "dexter_virtual"
            payload["delivery"] = "none"
            return self._build_action_response(payload, args)

        click_like = (
            res["click_performed"]
            and not res["drag_performed"]
            and res["scroll_ticks"] == 0
            and res["click_button"] in ("left", "right")
            and res["click_x"] is not None
            and res["click_y"] is not None
        )
        if click_like:
            button = str(res["click_button"])
            count = 1
            if kind == "double_click" or res.get("click_count", 1) >= 2:
                count = 2
            elif kind == "triple_click":
                count = 3
            x = int(res["click_x"])
            y = int(res["click_y"])
            if delivery == "background":
                used_mode, click_res, click_ms, errors, used_window = self._dispatch_click_via_cua(
                    x=x,
                    y=y,
                    button=button,
                    count=count,
                    requested_delivery="background",
                )
                if used_mode is None or click_res is None:
                    raise RuntimeError(f"background click refused: {'; '.join(errors)}")
                payload["delivery"] = "background"
                payload["strategy"] = "dexter_background"
                payload["timings"]["dispatch_ms"] = round(res["timings"]["dispatch_ms"] + click_ms, 3)
                payload["click_result"] = click_res
                if used_window is not None:
                    payload["window"] = {
                        "pid": used_window.pid,
                        "window_id": used_window.window_id,
                        "title": used_window.title,
                        "app_name": used_window.app_name,
                        "bounds": used_window.bounds.to_map(),
                    }
            else:
                used_mode, click_res, click_ms, errors, used_window = self._dispatch_click_via_cua(
                    x=x,
                    y=y,
                    button=button,
                    count=count,
                    requested_delivery=delivery,
                )
                if used_mode is not None:
                    payload["delivery"] = used_mode
                    payload["strategy"] = f"dexter_{used_mode}"
                    payload["timings"]["dispatch_ms"] = round(res["timings"]["dispatch_ms"] + click_ms, 3)
                    payload["click_result"] = click_res
                    if delivery == "auto" and used_mode == "foreground":
                        try:
                            real_mouse.apply(baseline_cursor, False, False, 0)
                            real_mouse.release_all()
                            payload["cursor_restored"] = True
                        except Exception:
                            payload["cursor_restored"] = False
                    if used_window is not None:
                        payload["window"] = {
                            "pid": used_window.pid,
                            "window_id": used_window.window_id,
                            "title": used_window.title,
                            "app_name": used_window.app_name,
                            "bounds": used_window.bounds.to_map(),
                        }
                    if errors:
                        payload["delivery_fallback_errors"] = errors
                elif delivery == "auto":
                    fb_ms = self._cursor_fallback_click(x, y, button, count, safety_enabled)
                    payload["delivery"] = "cursor"
                    payload["strategy"] = "dexter_cursor_fallback"
                    payload["timings"]["dispatch_ms"] = round(res["timings"]["dispatch_ms"] + fb_ms, 3)
                    payload["delivery_fallback_errors"] = errors
                else:
                    raise RuntimeError(f"{delivery} click failed: {'; '.join(errors)}")
            payload["click_count"] = count
            payload["outcome"] = "released" if res["outcome"] in ("released", "complete") else res["outcome"]
            return self._build_action_response(payload, args, before_image=before_img)

        # Non-click gestures (drag, scroll, hover/move) need real cursor playback.
        if delivery == "background":
            raise RuntimeError(
                f"delivery='background' only supports click-like actions; Dexter predicted "
                f"drag={res['drag_performed']} scroll={res['scroll_ticks']} clicks={res['click_performed']}"
            )
        replay_mouse = self.mouse()
        replay_baseline = replay_mouse.position()
        replay_monitor = SafetyMonitor(
            real_position_fn=replay_mouse.position,
            cursor_control=True,
            baseline=replay_baseline,
            enabled=safety_enabled,
        )
        replay_events = list(vmouse.events)
        replay_disp_ms = 0.0
        replay_abort: str | None = None
        try:
            prev_pos = replay_baseline
            for ev_pos, ev_left, ev_right, ev_scroll in replay_events:
                reason = replay_monitor.poll()
                if reason:
                    replay_abort = reason
                    break
                t_d0 = time.perf_counter()
                replay_mouse.apply(ev_pos, ev_left, ev_right, ev_scroll)
                replay_disp_ms += (time.perf_counter() - t_d0) * 1000.0
                replay_monitor.note_commanded(ev_pos)
                prev_pos = ev_pos
                time.sleep(1.0 / max(1, int(res["control_hz"])))
            replay_mouse.apply(prev_pos, False, False, 0)
            replay_mouse.release_all()
        finally:
            try:
                replay_mouse.release_all()
            except Exception:
                pass
        payload["delivery"] = "cursor"
        payload["strategy"] = "dexter_cursor_replay"
        payload["timings"]["dispatch_ms"] = round(res["timings"]["dispatch_ms"] + replay_disp_ms, 3)
        if replay_abort:
            payload["outcome"] = "aborted_user_input"
            payload["abort_reason"] = replay_abort
        return self._build_action_response(payload, args, before_image=before_img)

    def handle_run_steps(self, args: dict[str, Any]) -> dict[str, Any]:
        steps = args.get("steps")
        if not isinstance(steps, list) or not steps:
            raise ValueError("steps must be a non-empty list")
        if len(steps) > 30:
            raise ValueError("steps max length is 30")

        default_pid = args.get("pid")
        default_title = args.get("window_title")
        default_view = args.get("view")
        default_delivery = str(args.get("delivery") or "auto")
        default_strategy = str(args.get("strategy") or "auto")
        raw_delay = args.get("delay_ms")
        delay_ms = max(0, min(int(80 if raw_delay is None else raw_delay), 2000))
        stop_on_error = bool(args.get("stop_on_error", True))
        verify_each = bool(args.get("verify_each", False))
        verify_final = bool(args.get("verify_final", True))
        return_image = bool(args.get("return_image", True))
        safety_enabled = bool(args.get("safety", True))

        t_start = time.perf_counter()
        before_img: Image.Image | None = None
        if verify_final:
            try:
                disp = self.capture.display_rect()
                want = self.resolve_wanted_rect(disp, default_view, default_title, default_pid)
                before_img, _ = self.capture.capture_rect_image(want)
            except Exception:
                before_img = None

        results: list[dict[str, Any]] = []
        obs_ms = 0.0
        inf_ms = 0.0
        disp_ms = 0.0
        aborted = False
        failed_steps = 0

        for idx, raw_step in enumerate(steps, 1):
            if not isinstance(raw_step, dict):
                failed_steps += 1
                results.append({"step": idx, "ok": False, "error": "step must be an object"})
                if stop_on_error:
                    break
                continue

            action = str(raw_step.get("action") or ("act" if raw_step.get("instruction") else "")).strip().lower()
            step_pid = raw_step.get("pid", default_pid)
            step_title = raw_step.get("window_title", default_title)
            step_delivery = str(raw_step.get("delivery") or default_delivery)
            step_strategy = str(raw_step.get("strategy") or default_strategy)

            try:
                if action == "sleep":
                    ms = max(0, min(int(raw_step.get("ms") or 100), 5000))
                    time.sleep(ms / 1000.0)
                    results.append({"step": idx, "action": "sleep", "ok": True, "ms": ms})
                elif action == "bring_to_front":
                    win = self.capture.resolve_window(window_title=step_title, pid=step_pid)
                    if win is None:
                        raise RuntimeError(f"Window not found for bring_to_front (window_title={step_title!r}, pid={step_pid!r})")
                    _, btf_ms = self.capture.bring_to_front(pid=win.pid, window_id=win.window_id)
                    disp_ms += btf_ms
                    results.append({"step": idx, "action": "bring_to_front", "ok": True, "pid": win.pid, "title": win.title})
                elif action in ("act", "click", "double_click", "right_click"):
                    instr = str(raw_step.get("instruction") or "").strip()
                    if not instr:
                        raise ValueError("instruction is required for click/act step")
                    if action == "double_click" and "double" not in instr.lower():
                        instr = f"Double-click {instr}"
                    elif action == "right_click" and "right" not in instr.lower():
                        instr = f"Right-click {instr}"
                    step_args: dict[str, Any] = {
                        "instruction": instr,
                        "strategy": step_strategy,
                        "delivery": step_delivery,
                        "safety": safety_enabled,
                        "return_image": False,
                        "verify": verify_each,
                    }
                    if raw_step.get("target_text"):
                        step_args["target_text"] = raw_step["target_text"]
                    if step_pid is not None:
                        step_args["pid"] = step_pid
                    if step_title:
                        step_args["window_title"] = step_title
                    if default_view is not None:
                        step_args["view"] = default_view
                    out = self.handle_act(step_args)
                    payload = json.loads(out["content"][0]["text"])
                    t = (out.get("_meta") or {}).get("cua_timings") or {}
                    obs_ms += float(t.get("observation_ms") or 0.0)
                    inf_ms += float(t.get("inference_ms") or 0.0)
                    disp_ms += float(t.get("dispatch_ms") or 0.0)
                    entry: dict[str, Any] = {
                        "step": idx,
                        "action": action,
                        "instruction": instr,
                        "ok": True,
                        "strategy": payload.get("strategy"),
                        "delivery": payload.get("delivery"),
                        "outcome": payload.get("outcome"),
                        "element": (payload.get("element") or {}).get("label"),
                        "click_x": payload.get("click_x"),
                        "click_y": payload.get("click_y"),
                    }
                    if "visual_diff" in payload:
                        entry["visual_diff"] = payload["visual_diff"]
                    results.append(entry)
                    if payload.get("outcome") == "aborted_user_input":
                        aborted = True
                        break
                elif action in ("type_text", "press_key", "hotkey"):
                    win = self.capture.resolve_window(window_title=step_title, pid=step_pid)
                    mode = "foreground" if step_delivery == "foreground" else "background"
                    modes = [mode, "foreground"] if step_delivery == "auto" and mode == "background" else [mode]
                    last_err: Exception | None = None
                    sent_mode: str | None = None
                    step_disp_ms = 0.0
                    for m in modes:
                        try:
                            if action == "type_text":
                                text = str(raw_step.get("text") or "")
                                _, step_disp_ms = self.capture.type_text(
                                    text=text,
                                    pid=win.pid if win else step_pid,
                                    window_id=win.window_id if win else None,
                                    delivery_mode=m,
                                )
                            elif action == "press_key":
                                key = str(raw_step.get("key") or "").strip()
                                if not key:
                                    raise ValueError("press_key requires 'key'")
                                _, step_disp_ms = self.capture.press_key(
                                    key=key,
                                    modifiers=raw_step.get("modifiers"),
                                    pid=win.pid if win else step_pid,
                                    window_id=win.window_id if win else None,
                                    delivery_mode=m,
                                )
                            else:
                                keys = raw_step.get("keys")
                                if not isinstance(keys, list) or len(keys) < 2:
                                    raise ValueError("hotkey requires 'keys' list of length >= 2")
                                _, step_disp_ms = self.capture.hotkey(
                                    keys=[str(k) for k in keys],
                                    pid=win.pid if win else step_pid,
                                    window_id=win.window_id if win else None,
                                    delivery_mode=m,
                                )
                            sent_mode = m
                            break
                        except Exception as err:
                            last_err = err
                    if sent_mode is None:
                        raise last_err or RuntimeError(f"{action} failed")
                    disp_ms += step_disp_ms
                    results.append({"step": idx, "action": action, "ok": True, "delivery": sent_mode})
                else:
                    raise ValueError(f"Unsupported step action: {action!r}")
            except Exception as err:
                failed_steps += 1
                results.append({"step": idx, "action": action, "ok": False, "error": str(err)})
                if stop_on_error:
                    break

            if delay_ms > 0 and idx < len(steps):
                time.sleep(delay_ms / 1000.0)

        summary_payload: dict[str, Any] = {
            "mode": "run_steps",
            "steps_requested": len(steps),
            "steps_executed": len(results),
            "steps_succeeded": sum(1 for r in results if r.get("ok")),
            "steps_failed": failed_steps,
            "aborted_user_input": aborted,
            "elapsed_s": round(time.perf_counter() - t_start, 3),
            "results": results,
            "timings": {
                "observation_ms": round(obs_ms, 3),
                "inference_ms": round(inf_ms, 3),
                "dispatch_ms": round(disp_ms, 3),
            },
        }
        return self._build_action_response(
            summary_payload,
            {
                "return_image": return_image,
                "verify": verify_final,
                "view": default_view,
                "window_title": default_title,
                "pid": default_pid,
            },
            before_image=before_img,
        )

    def call_tool(self, name: str, args: dict[str, Any]) -> dict[str, Any]:
        if name == "cua_pointer_status":
            return self.handle_status(args)
        if name == "cua_pointer_ground":
            return self.handle_ground(args)
        if name == "cua_pointer_act":
            return self.handle_act(args)
        if name == "cua_pointer_run_steps":
            return self.handle_run_steps(args)
        raise ValueError(f"Unknown tool: {name}")


# ---------------------------------------------------------------------------
# Stdio JSON-RPC 2.0 MCP loop
# ---------------------------------------------------------------------------

def _write_jsonrpc(msg: dict[str, Any]) -> None:
    sys.stdout.write(json.dumps(msg, separators=(",", ":")) + "\n")
    sys.stdout.flush()


def run_stdio_mcp() -> None:
    runtime = DexterMcpRuntime()
    for raw_line in sys.stdin:
        line = raw_line.strip()
        if not line:
            continue
        try:
            req = json.loads(line)
        except json.JSONDecodeError:
            continue
        req_id = req.get("id")
        method = req.get("method", "")
        params = req.get("params") or {}

        if method == "initialize":
            _write_jsonrpc(
                {
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "protocolVersion": "2024-11-05",
                        "capabilities": {"tools": {}},
                        "serverInfo": {"name": "cua-pointer", "version": PACKAGE_VERSION},
                    },
                }
            )
        elif method in ("notifications/initialized", "notifications/cancelled"):
            continue
        elif method == "ping":
            _write_jsonrpc({"jsonrpc": "2.0", "id": req_id, "result": {}})
        elif method == "tools/list":
            _write_jsonrpc({"jsonrpc": "2.0", "id": req_id, "result": {"tools": TOOLS}})
        elif method == "tools/call":
            name = params.get("name", "")
            arguments = params.get("arguments") or {}
            try:
                result = runtime.call_tool(name, arguments)
                _write_jsonrpc({"jsonrpc": "2.0", "id": req_id, "result": result})
            except Exception as err:
                _write_jsonrpc(
                    {
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": {
                            "isError": True,
                            "content": [{"type": "text", "text": f"cua-pointer error: {err}"}],
                        },
                    }
                )
        elif req_id is not None:
            _write_jsonrpc(
                {
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "error": {"code": -32601, "message": f"Method not found: {method}"},
                }
            )


if __name__ == "__main__":
    run_stdio_mcp()
