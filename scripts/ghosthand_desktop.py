#!/usr/bin/env python3
"""The real desktop on GNOME Wayland: which windows are open, and input that reaches all of them.

X11 calls only see and reach XWayland windows. Here the window list and window activation come from
the WinRects shell extension, and the mouse and keyboard are kernel uinput devices, which the
compositor treats like real hardware.
"""
from __future__ import annotations

import ast
import json
import subprocess
import threading
import time
from typing import Any, Callable

from sight.uinput_io import UinputAbsolutePointer, UinputKeyboard, UinputRelativeMouse

_BUS = ["--session", "--dest", "org.cua.WinRects", "--object-path", "/org/cua/WinRects", "--method"]

# Linux key codes for names UinputKeyboard does not know.
_MODIFIERS = {
    "ctrl": 29, "control": 29, "control_l": 29, "shift": 42, "shift_l": 42, "alt": 56, "alt_l": 56,
    "super": 125, "super_l": 125, "meta": 125, "win": 125, "cmd": 125,
}
_EXTRA_KEYS = {
    **{f"f{i}": 58 + i for i in range(1, 11)}, "f11": 87, "f12": 88, "insert": 110, "page_up": 104, "page_down": 109,
    "prior": 104, "next": 109, "del": 111, "plus": 13, "minus": 12, "menu": 127, "print": 99,
}


def wait_checked(seconds: float, check: Callable[[], None] | None = None) -> None:
    """Sleep, but let `check` end the wait early by raising."""
    end = time.monotonic() + seconds
    while (left := end - time.monotonic()) > 0:
        if check is not None:
            check()
        time.sleep(min(left, 0.02))


class GnomeWindows:
    """Every normal window on the current workspace, X11 or Wayland, bottom to top."""

    def __init__(self, env: dict[str, str], *, ttl_s: float = 0.3, call: Callable[..., str] | None = None) -> None:
        self.env = env
        self.ttl_s = ttl_s
        self._lock = threading.Lock()
        self._rows: list[dict[str, Any]] = []
        self._ts = 0.0
        self._down_until = 0.0
        self._call = call or self._gdbus

    def _gdbus(self, method: str, *args: str) -> str:
        cmd = ["gdbus", "call", *_BUS, f"org.cua.WinRects.{method}", *args]
        return subprocess.run(cmd, env=self.env, capture_output=True, text=True, timeout=1.5, check=True).stdout

    def invalidate(self) -> None:
        with self._lock:
            self._ts = 0.0

    def list_windows(self, app_names: dict[int, str] | None = None) -> list[dict[str, Any]] | None:
        """None if the extension can't be reached (the caller then falls back to X11)."""
        with self._lock:
            now = time.monotonic()
            if self._ts and now - self._ts <= self.ttl_s:
                return [dict(r) for r in self._rows]
            if now < self._down_until:
                return None
            try:
                raw = json.loads(ast.literal_eval(self._call("GetRects").strip())[0])
            except (OSError, subprocess.SubprocessError, ValueError, SyntaxError, IndexError, TypeError):
                self._down_until = now + 5.0
                return None
            rows = []
            for w in raw:
                if not w.get("visible") or w.get("minimized"):
                    continue
                try:
                    pid = int(w.get("pid") or 0)
                    rows.append({
                        "window_id": int(w["id"]),
                        "pid": pid,
                        "title": str(w.get("title") or ""),
                        "app_name": (app_names or {}).get(pid) or self._process_name(pid),
                        "is_on_screen": True,
                        # The focused window counts as the top one even if another floats above it.
                        "z_index": int(w.get("stacking") or 0) + (1000 if w.get("focused") else 0),
                        "focused": bool(w.get("focused")),
                        "bounds": {"x": int(w["x"]), "y": int(w["y"]), "w": int(w["w"]), "h": int(w["h"])},
                        "buffer_xy": (int(w.get("buffer_x", w["x"])), int(w.get("buffer_y", w["y"]))),
                    })
                except (KeyError, TypeError, ValueError):
                    continue  # one odd window must not hide the others
            self._rows, self._ts = rows, now
            return [dict(r) for r in rows]

    @staticmethod
    def _process_name(pid: int) -> str:
        try:
            with open(f"/proc/{pid}/comm", encoding="utf-8") as fh:
                return fh.read().strip()
        except OSError:
            return ""

    def activate(self, window_id: int) -> bool:
        try:
            ok = "true" in self._call("Activate", str(int(window_id))).lower()
        except (OSError, subprocess.SubprocessError):
            ok = False
        self.invalidate()
        return ok


class UinputDesktopInput:
    """Same calls as DirectXTestInput, through kernel devices. Raises if an action could not be sent."""

    delivery = "uinput"

    def __init__(
        self,
        size: Callable[[], tuple[int, int]],
        windows: GnomeWindows,
    ) -> None:
        self._size = size
        self._windows = windows
        self._lock = threading.RLock()
        self.pointer = UinputAbsolutePointer()
        self.wheel = UinputRelativeMouse()
        self.keyboard = UinputKeyboard()
        self._ready = False

    def prepare(self) -> None:
        """Create the devices. The compositor needs a moment before it listens to a new one."""
        with self._lock:
            if self._ready:
                return
            for dev in (self.pointer, self.wheel, self.keyboard):
                if dev._ensure_open() is None:
                    raise RuntimeError(f"no virtual input device: {dev.error}")
            time.sleep(0.35)
            self._ready = True

    def cursor_pos(self) -> None:
        """Unknown. X11 keeps reporting an old spot while the pointer is over a Wayland window."""
        return None

    def _goto(self, x: int, y: int) -> None:
        self.prepare()
        w, h = self._size()
        x, y = max(0, min(w - 1, int(x))), max(0, min(h - 1, int(y)))
        # The kernel drops a position equal to the last one this device sent, even if the user has
        # moved the real mouse since. Arrive from the next pixel over so it always counts.
        near = x - 2 if x >= 2 else x + 2
        for px, py in ((near, y), (x, y)):
            if not self.pointer.move((px + 0.5) / w, (py + 0.5) / h, deadzone=0.0):
                raise RuntimeError(f"pointer move failed: {self.pointer.error}")
        time.sleep(0.012)  # one frame, so the window under the pointer knows it is there

    def move(self, x: int, y: int) -> float:
        with self._lock:
            t0 = time.perf_counter()
            self._goto(x, y)
            return (time.perf_counter() - t0) * 1000.0

    def click(self, x: int, y: int, button: str = "left", count: int = 1) -> float:
        with self._lock:
            t0 = time.perf_counter()
            self._goto(x, y)
            if not self.pointer.click(button, count):
                raise RuntimeError(f"click failed: {self.pointer.error}")
            self._windows.invalidate()
            return (time.perf_counter() - t0) * 1000.0

    def hold(
        self, x: int, y: int, button: str = "left", ms: int = 500, check: Callable[[], None] | None = None
    ) -> float:
        if button != "left":
            raise RuntimeError("only the left button can be held on this desktop")
        with self._lock:
            t0 = time.perf_counter()
            self._goto(x, y)
            try:
                if not self.pointer.set_left_button(True):
                    raise RuntimeError(f"hold failed: {self.pointer.error}")
                wait_checked(max(0.05, min(int(ms), 5000) / 1000.0), check)
            finally:
                self.pointer.set_left_button(False)
            return (time.perf_counter() - t0) * 1000.0

    def drag(
        self, x1: int, y1: int, x2: int, y2: int, steps: int = 24, check: Callable[[], None] | None = None
    ) -> float:
        with self._lock:
            t0 = time.perf_counter()
            w, h = self._size()
            self._goto(x1, y1)
            try:
                if not self.pointer.set_left_button(True):
                    raise RuntimeError(f"drag failed: {self.pointer.error}")
                time.sleep(0.03)
                for i in range(1, steps + 1):
                    if check is not None:
                        check()
                    f = i / steps
                    self.pointer.move((x1 + (x2 - x1) * f + 0.5) / w, (y1 + (y2 - y1) * f + 0.5) / h, deadzone=0.0)
                    time.sleep(0.008)
                time.sleep(0.03)
            finally:
                self.pointer.set_left_button(False)
            return (time.perf_counter() - t0) * 1000.0

    def scroll(self, x: int, y: int, ticks: int, check: Callable[[], None] | None = None) -> float:
        with self._lock:
            t0 = time.perf_counter()
            self._goto(x, y)
            step = 1 if ticks > 0 else -1
            for _ in range(min(abs(int(ticks)), 30)):
                if check is not None:
                    check()
                if not self.wheel.scroll_hires(120 * step):
                    raise RuntimeError(f"scroll failed: {self.wheel.error}")
                time.sleep(0.004)
            return (time.perf_counter() - t0) * 1000.0

    def type_text(self, text: str, check: Callable[[str], None] | None = None) -> float:
        with self._lock:
            self.prepare()
            t0 = time.perf_counter()
            missing = sorted({c for c in text if c.lower() not in self.keyboard._CHAR_MAP})
            if missing:  # check first: half a sentence is worse than none
                raise RuntimeError(f"can't type {' '.join(missing[:8])!r} with a US keyboard")
            if self.keyboard.type_text(text, check) != len(text):
                raise RuntimeError(f"typing stopped early: {self.keyboard.error}")
            return (time.perf_counter() - t0) * 1000.0

    def _code(self, key: str) -> tuple[int, bool]:
        kb, k = self.keyboard, key.strip().lower()
        code = kb._NAMED_KEYS.get(k) or _EXTRA_KEYS.get(k) or _MODIFIERS.get(k)
        if code:
            return code, False
        if len(k) == 1 and k in kb._CHAR_MAP:
            code, shift = kb._CHAR_MAP[k]
            return code, shift or (key.strip() != k)
        raise RuntimeError(f"unknown key {key!r}")

    def press_key(self, key: str, modifiers: list[str] | None = None) -> float:
        with self._lock:
            self.prepare()
            t0 = time.perf_counter()
            code, shift = self._code(key)
            # "Ctrl+S" means ctrl and s, not ctrl, shift and s.
            mods = [self._code(m)[0] for m in modifiers or []]
            if shift and not (mods and key.strip().isalpha()):
                mods.append(_MODIFIERS["shift"])
            kb, fd = self.keyboard, self.keyboard._ensure_open()
            down: list[int] = []
            try:
                with kb._lock:
                    try:
                        for c in [*mods, code]:
                            kb._emit(fd, kb._EV_KEY, c, 1)
                            kb._emit(fd, kb._EV_SYN, kb._SYN_REPORT, 0)
                            down.append(c)
                            time.sleep(0.004)
                    finally:
                        for c in reversed(down):  # never leave a modifier held
                            kb._emit(fd, kb._EV_KEY, c, 0)
                            kb._emit(fd, kb._EV_SYN, kb._SYN_REPORT, 0)
            except OSError as err:
                raise RuntimeError(f"key press failed: {err}") from err
            self._windows.invalidate()
            return (time.perf_counter() - t0) * 1000.0

    def hotkey(self, keys: list[str]) -> float:
        return self.press_key(keys[-1], modifiers=keys[:-1]) if keys else 0.0

    def focus_window(self, window_id: int) -> float:
        t0 = time.perf_counter()
        if not self._windows.activate(window_id):
            raise RuntimeError("could not bring that window to the front")
        time.sleep(0.05)
        return (time.perf_counter() - t0) * 1000.0

    def close(self) -> None:
        for dev in (self.pointer, self.wheel, self.keyboard):
            dev.close()
        self._ready = False


def screen_offset(frame: dict[str, int] | None, win: dict[str, Any]) -> tuple[int, int] | None:
    """How far to shift an app's reported control positions to get screen positions.

    Wayland apps measure from their own window corner, some with the drop shadow included. `frame` is
    the app's own idea of its window. None means it does not describe `win`, so positions can't be used.
    """
    if not frame:
        return None
    b, (bx, by) = win["bounds"], win.get("buffer_xy") or (win["bounds"]["x"], win["bounds"]["y"])
    fx, fy, fw = frame["x"], frame["y"], frame["w"]
    shadowed = b["w"] + 2 * (b["x"] - bx)
    if abs(fw - b["w"]) <= 8:
        ox, oy = b["x"], b["y"]
    elif abs(fw - shadowed) <= 8:
        ox, oy = bx, by
    else:
        return None
    return int(ox - fx), int(oy - fy)
