"""Native Linux /dev/uinput virtual devices (pure EV_ABS pointer, pure EV_REL mouse, keyboard)
plus passive physical-mouse watcher and GNOME focus-mode helper."""
from __future__ import annotations

import ctypes
import fcntl
import glob
import math
import os
import select
import struct
import subprocess
import threading
import time
from typing import Callable

from .ipc import resolve_graphical_env


class UinputAbsolutePointer:
    """Pure EV_ABS Linux kernel /dev/uinput direct pointer (ABS_X/ABS_Y + mouse buttons).

    Kept strictly pure EV_ABS (zero EV_REL bits) so libinput / GNOME Wayland always
    maps (0..65535, 0..65535) 1:1 across the full monitor geometry.
    """

    _UI_SET_EVBIT = 0x40045564
    _UI_SET_KEYBIT = 0x40045565
    _UI_SET_ABSBIT = 0x40045567
    _UI_SET_PROPBIT = 0x4004556E
    _UI_DEV_CREATE = 0x5501
    _UI_DEV_DESTROY = 0x5502

    _EV_SYN = 0x00
    _EV_KEY = 0x01
    _EV_ABS = 0x03
    _SYN_REPORT = 0x00
    _BTN_LEFT = 0x110
    _BTN_RIGHT = 0x111
    _BTN_MIDDLE = 0x112
    _ABS_X = 0x00
    _ABS_Y = 0x01
    _INPUT_PROP_DIRECT = 0x01
    _ABS_MAX = 65535

    def __init__(self) -> None:
        self._fd: int | None = None
        self._lock = threading.Lock()
        self._last_nx: float | None = None
        self._last_ny: float | None = None
        self._left_down: bool = False
        self.error: str | None = None

    def _ensure_open(self) -> int | None:
        if self._fd is not None:
            return self._fd
        try:
            fd = os.open("/dev/uinput", os.O_WRONLY | os.O_NONBLOCK)
            fcntl.ioctl(fd, self._UI_SET_EVBIT, self._EV_KEY)
            for btn in (self._BTN_LEFT, self._BTN_RIGHT, self._BTN_MIDDLE):
                fcntl.ioctl(fd, self._UI_SET_KEYBIT, btn)
            fcntl.ioctl(fd, self._UI_SET_EVBIT, self._EV_ABS)
            fcntl.ioctl(fd, self._UI_SET_ABSBIT, self._ABS_X)
            fcntl.ioctl(fd, self._UI_SET_ABSBIT, self._ABS_Y)
            try:
                fcntl.ioctl(fd, self._UI_SET_PROPBIT, self._INPUT_PROP_DIRECT)
            except OSError:
                pass

            name = b"Ghosthand Sight Pointer".ljust(80, b"\x00")
            input_id = struct.pack("HHHHI", 0x03, 0x1234, 0x5678, 1, 0)
            absmax = [0] * 64
            absmin = [0] * 64
            absfuzz = [0] * 64
            absflat = [0] * 64
            absmax[self._ABS_X] = self._ABS_MAX
            absmax[self._ABS_Y] = self._ABS_MAX
            uidev = (
                name
                + input_id
                + struct.pack("64i", *absmax)
                + struct.pack("64i", *absmin)
                + struct.pack("64i", *absfuzz)
                + struct.pack("64i", *absflat)
            )
            os.write(fd, uidev)
            fcntl.ioctl(fd, self._UI_DEV_CREATE)
            time.sleep(0.08)
            self._fd = fd
            self.error = None
            return fd
        except Exception as err:
            self.error = str(err)
            return None

    @staticmethod
    def _emit(fd: int, ev_type: int, code: int, value: int) -> None:
        os.write(fd, struct.pack("llHHi", 0, 0, ev_type, code, int(value)))

    def move(self, nx: float, ny: float, deadzone: float = 0.008) -> bool:
        nx = max(0.0, min(1.0, float(nx)))
        ny = max(0.0, min(1.0, float(ny)))
        with self._lock:
            if self._last_nx is not None and self._last_ny is not None:
                if math.hypot(nx - self._last_nx, ny - self._last_ny) < deadzone:
                    return True
            fd = self._ensure_open()
            if fd is None:
                return False
            ax = int(round(nx * self._ABS_MAX))
            ay = int(round(ny * self._ABS_MAX))
            try:
                self._emit(fd, self._EV_ABS, self._ABS_X, ax)
                self._emit(fd, self._EV_ABS, self._ABS_Y, ay)
                self._emit(fd, self._EV_SYN, self._SYN_REPORT, 0)
                self._last_nx, self._last_ny = nx, ny
                return True
            except OSError as err:
                self.error = str(err)
                return False

    def set_left_button(self, down: bool) -> bool:
        with self._lock:
            if down == self._left_down:
                return True
            fd = self._ensure_open()
            if fd is None:
                return False
            try:
                self._emit(fd, self._EV_KEY, self._BTN_LEFT, 1 if down else 0)
                self._emit(fd, self._EV_SYN, self._SYN_REPORT, 0)
                self._left_down = down
                return True
            except OSError as err:
                self.error = str(err)
                return False

    def click(self, button: str = "left", count: int = 1) -> bool:
        btn = self._BTN_RIGHT if button == "right" else (self._BTN_MIDDLE if button == "middle" else self._BTN_LEFT)
        with self._lock:
            fd = self._ensure_open()
            if fd is None:
                return False
            try:
                for i in range(max(1, min(int(count), 3))):
                    self._emit(fd, self._EV_KEY, btn, 1)
                    self._emit(fd, self._EV_SYN, self._SYN_REPORT, 0)
                    time.sleep(0.015)
                    self._emit(fd, self._EV_KEY, btn, 0)
                    self._emit(fd, self._EV_SYN, self._SYN_REPORT, 0)
                    if i + 1 < count:
                        time.sleep(0.045)
                if btn == self._BTN_LEFT:
                    self._left_down = False
                return True
            except OSError as err:
                self.error = str(err)
                return False

    def close(self) -> None:
        with self._lock:
            if self._fd is not None:
                if self._left_down:
                    try:
                        self._emit(self._fd, self._EV_KEY, self._BTN_LEFT, 0)
                        self._emit(self._fd, self._EV_SYN, self._SYN_REPORT, 0)
                    except Exception:
                        pass
                    self._left_down = False
                try:
                    fcntl.ioctl(self._fd, self._UI_DEV_DESTROY)
                except Exception:
                    pass
                try:
                    os.close(self._fd)
                except Exception:
                    pass
                self._fd = None


class UinputRelativeMouse:
    """Pure EV_REL Linux kernel /dev/uinput mouse for relative motion & hi-res scroll wheels."""

    _UI_SET_EVBIT = 0x40045564
    _UI_SET_KEYBIT = 0x40045565
    _UI_SET_RELBIT = 0x40045566
    _UI_DEV_CREATE = 0x5501
    _UI_DEV_DESTROY = 0x5502

    _EV_SYN = 0x00
    _EV_KEY = 0x01
    _EV_REL = 0x02
    _SYN_REPORT = 0x00
    _BTN_LEFT = 0x110
    _BTN_RIGHT = 0x111
    _BTN_MIDDLE = 0x112
    _REL_X = 0x00
    _REL_Y = 0x01
    _REL_HWHEEL = 0x06
    _REL_WHEEL = 0x08
    _REL_WHEEL_HI_RES = 0x0B
    _REL_HWHEEL_HI_RES = 0x0C

    def __init__(self) -> None:
        self._fd: int | None = None
        self._lock = threading.Lock()
        self._left_down = False
        self.error: str | None = None

    def _ensure_open(self) -> int | None:
        if self._fd is not None:
            return self._fd
        try:
            fd = os.open("/dev/uinput", os.O_WRONLY | os.O_NONBLOCK)
            fcntl.ioctl(fd, self._UI_SET_EVBIT, self._EV_KEY)
            for b in (self._BTN_LEFT, self._BTN_RIGHT, self._BTN_MIDDLE):
                fcntl.ioctl(fd, self._UI_SET_KEYBIT, b)
            fcntl.ioctl(fd, self._UI_SET_EVBIT, self._EV_REL)
            for r in (
                self._REL_X, self._REL_Y,
                self._REL_WHEEL, self._REL_HWHEEL,
                self._REL_WHEEL_HI_RES, self._REL_HWHEEL_HI_RES,
            ):
                fcntl.ioctl(fd, self._UI_SET_RELBIT, r)
            name = b"Ghosthand Air Trackpad".ljust(80, b"\x00")
            input_id = struct.pack("HHHHI", 0x03, 0x1234, 0x567A, 1, 0)
            zeros = struct.pack("256i", *([0] * 256))
            os.write(fd, name + input_id + zeros)
            fcntl.ioctl(fd, self._UI_DEV_CREATE)
            time.sleep(0.08)
            self._fd = fd
            self.error = None
            return fd
        except Exception as err:
            self.error = str(err)
            return None

    @staticmethod
    def _emit(fd: int, ev_type: int, code: int, value: int) -> None:
        os.write(fd, struct.pack("llHHi", 0, 0, ev_type, code, int(value)))

    def move_rel(self, dx: int, dy: int) -> bool:
        if dx == 0 and dy == 0:
            return True
        with self._lock:
            fd = self._ensure_open()
            if fd is None:
                return False
            try:
                if dx != 0:
                    self._emit(fd, self._EV_REL, self._REL_X, dx)
                if dy != 0:
                    self._emit(fd, self._EV_REL, self._REL_Y, dy)
                self._emit(fd, self._EV_SYN, self._SYN_REPORT, 0)
                return True
            except OSError as err:
                self.error = str(err)
                return False

    def set_left_button(self, down: bool) -> bool:
        with self._lock:
            if down == self._left_down:
                return True
            fd = self._ensure_open()
            if fd is None:
                return False
            try:
                self._emit(fd, self._EV_KEY, self._BTN_LEFT, 1 if down else 0)
                self._emit(fd, self._EV_SYN, self._SYN_REPORT, 0)
                self._left_down = down
                return True
            except OSError as err:
                self.error = str(err)
                return False

    def click(self, button: str = "left", count: int = 1) -> bool:
        btn = self._BTN_RIGHT if button == "right" else (self._BTN_MIDDLE if button == "middle" else self._BTN_LEFT)
        with self._lock:
            fd = self._ensure_open()
            if fd is None:
                return False
            try:
                for i in range(max(1, min(int(count), 3))):
                    self._emit(fd, self._EV_KEY, btn, 1)
                    self._emit(fd, self._EV_SYN, self._SYN_REPORT, 0)
                    time.sleep(0.014)
                    self._emit(fd, self._EV_KEY, btn, 0)
                    self._emit(fd, self._EV_SYN, self._SYN_REPORT, 0)
                    if i + 1 < count:
                        time.sleep(0.045)
                if btn == self._BTN_LEFT:
                    self._left_down = False
                return True
            except OSError as err:
                self.error = str(err)
                return False

    def scroll_hires(self, v_120: int, h_120: int = 0) -> bool:
        if v_120 == 0 and h_120 == 0:
            return True
        with self._lock:
            fd = self._ensure_open()
            if fd is None:
                return False
            try:
                if v_120 != 0:
                    self._emit(fd, self._EV_REL, self._REL_WHEEL_HI_RES, v_120)
                    ticks = int(v_120 / 120)
                    if ticks != 0:
                        self._emit(fd, self._EV_REL, self._REL_WHEEL, ticks)
                if h_120 != 0:
                    self._emit(fd, self._EV_REL, self._REL_HWHEEL_HI_RES, h_120)
                    hticks = int(h_120 / 120)
                    if hticks != 0:
                        self._emit(fd, self._EV_REL, self._REL_HWHEEL, hticks)
                self._emit(fd, self._EV_SYN, self._SYN_REPORT, 0)
                return True
            except OSError as err:
                self.error = str(err)
                return False

    def close(self) -> None:
        with self._lock:
            if self._fd is not None:
                if self._left_down:
                    try:
                        self._emit(self._fd, self._EV_KEY, self._BTN_LEFT, 0)
                        self._emit(self._fd, self._EV_SYN, self._SYN_REPORT, 0)
                    except Exception:
                        pass
                    self._left_down = False
                try:
                    fcntl.ioctl(self._fd, self._UI_DEV_DESTROY)
                except Exception:
                    pass
                try:
                    os.close(self._fd)
                except Exception:
                    pass
                self._fd = None


class UinputKeyboard:
    """Native Linux kernel /dev/uinput virtual keyboard (works on ALL Wayland & X11 apps)."""

    _UI_SET_EVBIT = 0x40045564
    _UI_SET_KEYBIT = 0x40045565
    _UI_DEV_CREATE = 0x5501
    _UI_DEV_DESTROY = 0x5502
    _EV_SYN = 0x00
    _EV_KEY = 0x01
    _SYN_REPORT = 0x00
    _KEY_LEFTSHIFT = 42
    _KEY_LEFTCTRL = 29

    _CHAR_MAP: dict[str, tuple[int, bool]] = {
        "1": (2, False), "!": (2, True), "2": (3, False), "@": (3, True),
        "3": (4, False), "#": (4, True), "4": (5, False), "$": (5, True),
        "5": (6, False), "%": (6, True), "6": (7, False), "^": (7, True),
        "7": (8, False), "&": (8, True), "8": (9, False), "*": (9, True),
        "9": (10, False), "(": (10, True), "0": (11, False), ")": (11, True),
        "-": (12, False), "_": (12, True), "=": (13, False), "+": (13, True),
        "\t": (15, False), "\n": (28, False), " ": (57, False),
        "q": (16, False), "w": (17, False), "e": (18, False), "r": (19, False),
        "t": (20, False), "y": (21, False), "u": (22, False), "i": (23, False),
        "o": (24, False), "p": (25, False), "[": (26, False), "{": (26, True),
        "]": (27, False), "}": (27, True), "a": (30, False), "s": (31, False),
        "d": (32, False), "f": (33, False), "g": (34, False), "h": (35, False),
        "j": (36, False), "k": (37, False), "l": (38, False), ";": (39, False),
        ":": (39, True), "'": (40, False), '"': (40, True), "`": (41, False),
        "~": (41, True), "\\": (43, False), "|": (43, True), "z": (44, False),
        "x": (45, False), "c": (46, False), "v": (47, False), "b": (48, False),
        "n": (49, False), "m": (50, False), ",": (51, False), "<": (51, True),
        ".": (52, False), ">": (52, True), "/": (53, False), "?": (53, True),
    }
    _NAMED_KEYS: dict[str, int] = {
        "escape": 1, "esc": 1, "backspace": 14, "tab": 15, "enter": 28, "return": 28,
        "space": 57, "up": 103, "left": 105, "right": 106, "down": 108,
        "pageup": 104, "pagedown": 109, "delete": 111, "home": 102, "end": 107,
    }

    def __init__(self) -> None:
        self._fd: int | None = None
        self._lock = threading.Lock()
        self.error: str | None = None

    def _ensure_open(self) -> int | None:
        if self._fd is not None:
            return self._fd
        try:
            fd = os.open("/dev/uinput", os.O_WRONLY | os.O_NONBLOCK)
            fcntl.ioctl(fd, self._UI_SET_EVBIT, self._EV_KEY)
            for kc in range(1, 128):
                fcntl.ioctl(fd, self._UI_SET_KEYBIT, kc)
            name = b"Ghosthand Sight Keyboard".ljust(80, b"\x00")
            input_id = struct.pack("HHHHI", 0x03, 0x1234, 0x5679, 1, 0)
            zeros = struct.pack("256i", *([0] * 256))
            os.write(fd, name + input_id + zeros)
            fcntl.ioctl(fd, self._UI_DEV_CREATE)
            time.sleep(0.08)
            self._fd = fd
            self.error = None
            return fd
        except Exception as err:
            self.error = str(err)
            return None

    @staticmethod
    def _emit(fd: int, ev_type: int, code: int, value: int) -> None:
        os.write(fd, struct.pack("llHHi", 0, 0, ev_type, code, int(value)))

    def _tap(self, fd: int, code: int, shift: bool = False, ctrl: bool = False) -> None:
        if ctrl:
            self._emit(fd, self._EV_KEY, self._KEY_LEFTCTRL, 1)
        if shift:
            self._emit(fd, self._EV_KEY, self._KEY_LEFTSHIFT, 1)
        if ctrl or shift:
            self._emit(fd, self._EV_SYN, self._SYN_REPORT, 0)
        self._emit(fd, self._EV_KEY, code, 1)
        self._emit(fd, self._EV_SYN, self._SYN_REPORT, 0)
        self._emit(fd, self._EV_KEY, code, 0)
        self._emit(fd, self._EV_SYN, self._SYN_REPORT, 0)
        if shift:
            self._emit(fd, self._EV_KEY, self._KEY_LEFTSHIFT, 0)
        if ctrl:
            self._emit(fd, self._EV_KEY, self._KEY_LEFTCTRL, 0)
        if ctrl or shift:
            self._emit(fd, self._EV_SYN, self._SYN_REPORT, 0)
        time.sleep(0.0025)

    def press_key(self, key: str, count: int = 1, ctrl: bool = False) -> bool:
        k = key.strip().lower()
        kc = self._NAMED_KEYS.get(k)
        if kc is None and len(k) == 1 and k in self._CHAR_MAP:
            kc = self._CHAR_MAP[k][0]
        if kc is None:
            return False
        with self._lock:
            fd = self._ensure_open()
            if fd is None:
                return False
            try:
                for _ in range(max(1, min(int(count), 200))):
                    self._tap(fd, kc, ctrl=ctrl)
                return True
            except OSError as err:
                self.error = str(err)
                return False

    def type_text(self, text: str, check: Callable[[str], None] | None = None) -> int:
        """`check` runs before each character. What it raises ends the typing there."""
        if not text:
            return 0
        with self._lock:
            fd = self._ensure_open()
            if fd is None:
                return 0
            typed = 0
            try:
                for ch in text:
                    if check is not None:
                        check(ch)
                    if "A" <= ch <= "Z":
                        kc, _ = self._CHAR_MAP[ch.lower()]
                        self._tap(fd, kc, shift=True)
                        typed += 1
                    elif ch in self._CHAR_MAP:
                        kc, sh = self._CHAR_MAP[ch]
                        self._tap(fd, kc, shift=sh)
                        typed += 1
                return typed
            except OSError as err:
                self.error = str(err)
                return typed

    def close(self) -> None:
        with self._lock:
            if self._fd is not None:
                try:
                    fcntl.ioctl(self._fd, self._UI_DEV_DESTROY)
                except Exception:
                    pass
                try:
                    os.close(self._fd)
                except Exception:
                    pass
                self._fd = None


class PhysicalMouseWatcher:
    """Passive read-only watcher on physical /dev/input/by-id/*-event-mouse devices.

    Tracks both cursor movement (for auto-yielding hand control) and physical left-clicks
    (for zero-effort online gaze drift adaptation).
    """

    _EV_FMT = "llHHi"
    _EV_SIZE = struct.calcsize(_EV_FMT)
    _EV_KEY = 0x01
    _BTN_LEFT = 0x110

    def __init__(self) -> None:
        self.last_move_ts: float = 0.0
        self.last_click_ts: float = 0.0
        self._click_lock = threading.Lock()
        self._click_pending: float | None = None
        self._stop = threading.Event()
        self._thread: threading.Thread | None = None

    def start(self) -> None:
        self._thread = threading.Thread(target=self._run, daemon=True)
        self._thread.start()

    def stop(self) -> None:
        self._stop.set()

    def consume_click(self) -> float | None:
        """Return and clear the timestamp of the most recent physical left-click, if any."""
        with self._click_lock:
            ts = self._click_pending
            self._click_pending = None
            return ts

    def _run(self) -> None:
        fds: list[int] = []
        for path in sorted(glob.glob("/dev/input/by-id/*-event-mouse")):
            try:
                fds.append(os.open(path, os.O_RDONLY | os.O_NONBLOCK))
            except OSError:
                continue
        if not fds:
            return
        try:
            while not self._stop.is_set():
                r, _, _ = select.select(fds, [], [], 0.25)
                for fd in r:
                    try:
                        data = os.read(fd, self._EV_SIZE * 32)
                        if not data:
                            continue
                        now = time.monotonic()
                        self.last_move_ts = now
                        n_ev = len(data) // self._EV_SIZE
                        for i in range(n_ev):
                            _, _, ev_type, code, val = struct.unpack_from(self._EV_FMT, data, i * self._EV_SIZE)
                            if ev_type == self._EV_KEY and code == self._BTN_LEFT and val == 1:
                                self.last_click_ts = now
                                with self._click_lock:
                                    self._click_pending = now
                    except OSError:
                        pass
        finally:
            for fd in fds:
                try:
                    os.close(fd)
                except OSError:
                    pass


class PhysicalKeyboardWatcher:
    """Passive read-only watcher on physical /dev/input/by-id/*-event-kbd devices.

    Detects typing activity (without logging any keycodes) so air-trackpad hand control
    never hijacks the cursor while your hands are moving over or lifting off the keyboard.
    """

    _EV_FMT = "llHHi"
    _EV_SIZE = struct.calcsize(_EV_FMT)
    _EV_KEY = 0x01

    def __init__(self) -> None:
        self.last_key_ts: float = 0.0
        self._stop = threading.Event()
        self._thread: threading.Thread | None = None

    def start(self) -> None:
        self._thread = threading.Thread(target=self._run, daemon=True)
        self._thread.start()

    def stop(self) -> None:
        self._stop.set()

    def _run(self) -> None:
        fds: list[int] = []
        for path in sorted(glob.glob("/dev/input/by-id/*-event-kbd")):
            try:
                fds.append(os.open(path, os.O_RDONLY | os.O_NONBLOCK))
            except OSError:
                continue
        if not fds:
            return
        try:
            while not self._stop.is_set():
                r, _, _ = select.select(fds, [], [], 0.25)
                for fd in r:
                    try:
                        data = os.read(fd, self._EV_SIZE * 32)
                        if not data:
                            continue
                        n_ev = len(data) // self._EV_SIZE
                        for i in range(n_ev):
                            _, _, ev_type, _code, val = struct.unpack_from(self._EV_FMT, data, i * self._EV_SIZE)
                            if ev_type == self._EV_KEY and val in (1, 2):
                                self.last_key_ts = time.monotonic()
                                break
                    except OSError:
                        pass
        finally:
            for fd in fds:
                try:
                    os.close(fd)
                except OSError:
                    pass


class DesktopCursorReader:
    """Zero-subprocess X11/XWayland desktop pointer & Escape-key query (zero /dev/input permissions needed)."""

    def __init__(self, screen_w: int = 1920, screen_h: int = 1080) -> None:
        self.screen_w = max(1, int(screen_w))
        self.screen_h = max(1, int(screen_h))
        self._x11: Any = None
        self._dpy: int | None = None
        self._root: int = 0
        self._failed: bool = False
        self._keymap_buf = (ctypes.c_char * 32)()

    @property
    def available(self) -> bool:
        return self._ensure()

    def _ensure(self) -> bool:
        if self._dpy:
            return True
        if self._failed:
            return False
        try:
            x11 = ctypes.CDLL("libX11.so.6")
            x11.XOpenDisplay.argtypes = [ctypes.c_char_p]
            x11.XOpenDisplay.restype = ctypes.c_void_p
            x11.XCloseDisplay.argtypes = [ctypes.c_void_p]
            x11.XDefaultRootWindow.argtypes = [ctypes.c_void_p]
            x11.XDefaultRootWindow.restype = ctypes.c_ulong
            x11.XQueryPointer.argtypes = [
                ctypes.c_void_p, ctypes.c_ulong,
                ctypes.POINTER(ctypes.c_ulong), ctypes.POINTER(ctypes.c_ulong),
                ctypes.POINTER(ctypes.c_int), ctypes.POINTER(ctypes.c_int),
                ctypes.POINTER(ctypes.c_int), ctypes.POINTER(ctypes.c_int),
                ctypes.POINTER(ctypes.c_uint),
            ]
            x11.XQueryPointer.restype = ctypes.c_int
            x11.XQueryKeymap.argtypes = [ctypes.c_void_p, ctypes.c_char * 32]
            x11.XQueryKeymap.restype = ctypes.c_int
            env = resolve_graphical_env()
            disp = (env.get("DISPLAY") or ":0").encode("utf-8")
            dpy = x11.XOpenDisplay(disp)
            if not dpy:
                self._failed = True
                return False
            self._x11 = x11
            self._dpy = dpy
            self._root = int(x11.XDefaultRootWindow(dpy))
            return True
        except Exception:
            self._failed = True
            return False

    def query_px(self) -> tuple[int, int, bool] | None:
        """Return (root_x, root_y, left_button_down) in desktop pixels via XQueryPointer."""
        if not self._ensure() or not self._dpy or not self._x11:
            return None
        try:
            rr, cr = ctypes.c_ulong(), ctypes.c_ulong()
            rx, ry, wx, wy = ctypes.c_int(), ctypes.c_int(), ctypes.c_int(), ctypes.c_int()
            mask = ctypes.c_uint()
            ok = self._x11.XQueryPointer(
                self._dpy, self._root,
                ctypes.byref(rr), ctypes.byref(cr),
                ctypes.byref(rx), ctypes.byref(ry),
                ctypes.byref(wx), ctypes.byref(wy),
                ctypes.byref(mask),
            )
            if not ok:
                return None
            left_down = bool(int(mask.value) & 0x100)  # X11 Button1Mask
            return int(rx.value), int(ry.value), left_down
        except Exception:
            return None

    def query_escape_down(self) -> bool:
        """Return True if the physical Escape key (X11 keycode 9) is currently pressed."""
        if not self._ensure() or not self._dpy or not self._x11:
            return False
        try:
            self._x11.XQueryKeymap(self._dpy, self._keymap_buf)
            # X11 standard evdev keycode for Escape is 9 -> byte 1 (9 // 8), bit 1 (9 % 8)
            return bool(self._keymap_buf[1][0] & 0x02)
        except Exception:
            return False

    def query_norm(self) -> tuple[float, float] | None:
        res = self.query_state()
        return (res[0], res[1]) if res is not None else None

    def query_state(self) -> tuple[float, float, bool] | None:
        """Return (nx, ny, left_button_down) via zero-subprocess XQueryPointer."""
        px = self.query_px()
        if px is None:
            return None
        rx, ry, left_down = px
        nx = max(0.0, min(1.0, float(rx) / float(self.screen_w)))
        ny = max(0.0, min(1.0, float(ry) / float(self.screen_h)))
        return nx, ny, left_down

    def close(self) -> None:
        if self._dpy and self._x11:
            try:
                self._x11.XCloseDisplay(self._dpy)
            except Exception:
                pass
        self._dpy = None


class GnomeFocusController:
    """Optional GNOME Wayland focus-follows-mouse ('sloppy') manager with clean restore."""

    def __init__(self) -> None:
        self._orig_focus_mode: str | None = None
        self._orig_auto_raise: str | None = None
        self._enabled = False

    def _gsettings(self, *args: str) -> str | None:
        try:
            env = resolve_graphical_env()
            out = subprocess.check_output(["gsettings", *args], env=env, text=True, timeout=1.5, stderr=subprocess.DEVNULL)
            return out.strip()
        except Exception:
            return None

    def set_enabled(self, enabled: bool) -> bool:
        if enabled == self._enabled:
            return True
        if enabled:
            if self._orig_focus_mode is None:
                self._orig_focus_mode = self._gsettings("get", "org.gnome.desktop.wm.preferences", "focus-mode") or "'click'"
                self._orig_auto_raise = self._gsettings("get", "org.gnome.desktop.wm.preferences", "auto-raise") or "false"
            self._gsettings("set", "org.gnome.desktop.wm.preferences", "focus-mode", "sloppy")
            self._gsettings("set", "org.gnome.desktop.wm.preferences", "auto-raise", "true")
            self._gsettings("set", "org.gnome.desktop.wm.preferences", "auto-raise-delay", "280")
            self._enabled = True
            return True
        if self._orig_focus_mode is not None:
            self._gsettings("set", "org.gnome.desktop.wm.preferences", "focus-mode", self._orig_focus_mode.strip("'\""))
        if self._orig_auto_raise is not None:
            self._gsettings("set", "org.gnome.desktop.wm.preferences", "auto-raise", self._orig_auto_raise)
        self._enabled = False
        return True
