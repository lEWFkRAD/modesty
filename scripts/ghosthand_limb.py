#!/usr/bin/env python3
"""Ghosthand Fleet Limb (`ghosthand_limb.py`) — zero-dependency remote GUI reflex node.

Runs inside a remote machine's interactive desktop session (Windows Session 1 via
Task Scheduler, macOS Aqua via LaunchAgent gui/501, or Linux X11) and binds ONLY
on the machine's Tailscale IP (:8768) with Bearer-token authentication.

Onyx-Linux's unified `ghosthand.service` keeps ALL heavy AI (Dexter-1-0.8B CUDA Graph +
GPU CUDA NCC cache + Qwen4) centralized on the RTX PRO 6000, while each remote limb
provides fast native screen capture, window listing, and sub-millisecond input dispatch
using only Python stdlib + OS native C APIs (zero third-party pip packages required).

Endpoints (all require `Authorization: Bearer <token>`):
  GET  /health     OS, hostname, display geometry, window count, last_capture_ms
  GET  /windows    List of visible top-level windows (window_id, pid, title, bounds)
  GET  /frame.jpg  Fast native JPEG capture of the interactive display
  POST /act        Dispatch native input: click, double_click, right_click, drag,
                   scroll, type, key, hotkey, focus, launch, close
"""
from __future__ import annotations

import argparse
import ctypes
import ctypes.wintypes
import http.server
import io
import json
import os
import platform
import shlex
import socket
import socketserver
import subprocess
import sys
import tempfile
import threading
import time
from typing import Any

SYS = platform.system()
DEFAULT_PORT = 8768


# ===========================================================================
# Windows Native Backend (Pure ctypes: user32 + gdi32 + gdiplus — ZERO deps!)
# ===========================================================================

if SYS == "Windows":
    _user32 = ctypes.windll.user32
    _gdi32 = ctypes.windll.gdi32
    _ole32 = ctypes.windll.ole32
    _gdiplus = ctypes.windll.gdiplus

    # Make process per-monitor DPI aware so screen coords match pixels 1:1
    try:
        ctypes.windll.shcore.SetProcessDpiAwareness(2)
    except Exception:
        try:
            _user32.SetProcessDPIAware()
        except Exception:
            pass

    class _GdiplusStartupInput(ctypes.Structure):
        _fields_ = [
            ("GdiplusVersion", ctypes.c_uint32),
            ("DebugEventCallback", ctypes.c_void_p),
            ("SuppressBackgroundThread", ctypes.c_int),
            ("SuppressExternalCodecs", ctypes.c_int),
        ]

    class _GUID(ctypes.Structure):
        _fields_ = [
            ("Data1", ctypes.c_uint32),
            ("Data2", ctypes.c_uint16),
            ("Data3", ctypes.c_uint16),
            ("Data4", ctypes.c_ubyte * 8),
        ]

    class _EncoderParameter(ctypes.Structure):
        _fields_ = [
            ("Guid", _GUID),
            ("NumberOfValues", ctypes.c_ulong),
            ("Type", ctypes.c_ulong),
            ("Value", ctypes.c_void_p),
        ]

    class _EncoderParameters(ctypes.Structure):
        _fields_ = [
            ("Count", ctypes.c_uint),
            ("Parameter", _EncoderParameter * 1),
        ]

    class _MOUSEINPUT(ctypes.Structure):
        _fields_ = [
            ("dx", ctypes.c_long), ("dy", ctypes.c_long), ("mouseData", ctypes.c_ulong),
            ("dwFlags", ctypes.c_ulong), ("time", ctypes.c_ulong), ("dwExtraInfo", ctypes.POINTER(ctypes.c_ulong)),
        ]

    class _KEYBDINPUT(ctypes.Structure):
        _fields_ = [
            ("wVk", ctypes.c_ushort), ("wScan", ctypes.c_ushort), ("dwFlags", ctypes.c_ulong),
            ("time", ctypes.c_ulong), ("dwExtraInfo", ctypes.POINTER(ctypes.c_ulong)),
        ]

    class _HARDWAREINPUT(ctypes.Structure):
        _fields_ = [("uMsg", ctypes.c_ulong), ("wParamL", ctypes.c_ushort), ("wParamH", ctypes.c_ushort)]

    class _INPUT_UNION(ctypes.Union):
        _fields_ = [("mi", _MOUSEINPUT), ("ki", _KEYBDINPUT), ("hi", _HARDWAREINPUT)]

    class _INPUT(ctypes.Structure):
        _fields_ = [("type", ctypes.c_ulong), ("union", _INPUT_UNION)]

    # JPEG CLSID {557CF401-1A04-11D3-9A73-0000F81EF32E}
    _CLSID_JPEG = _GUID(0x557CF401, 0x1A04, 0x11D3, (ctypes.c_ubyte * 8)(0x9A, 0x73, 0x00, 0x00, 0xF8, 0x1E, 0xF3, 0x2E))
    # EncoderQuality GUID {1D5BE4B5-FA4A-452D-9CDD-5DB35105E7EB}
    _GUID_QUALITY = _GUID(0x1D5BE4B5, 0xFA4A, 0x452D, (ctypes.c_ubyte * 8)(0x9C, 0xDD, 0x5D, 0xB3, 0x51, 0x05, 0xE7, 0xEB))

    _WIN_VK: dict[str, int] = {
        "return": 0x0D, "enter": 0x0D, "ret": 0x0D, "tab": 0x09, "escape": 0x1B, "esc": 0x1B,
        "backspace": 0x08, "bs": 0x08, "delete": 0x2E, "del": 0x2E, "space": 0x20,
        "up": 0x26, "down": 0x28, "left": 0x25, "right": 0x27,
        "home": 0x24, "end": 0x23, "pageup": 0x21, "pagedown": 0x22,
        "ctrl": 0x11, "control": 0x11, "control_l": 0x11,
        "alt": 0x12, "alt_l": 0x12, "shift": 0x10, "shift_l": 0x10,
        "win": 0x5B, "super": 0x5B, "super_l": 0x5B, "meta": 0x5B,
        "f1": 0x70, "f2": 0x71, "f3": 0x72, "f4": 0x73, "f5": 0x74, "f6": 0x75,
        "f7": 0x76, "f8": 0x77, "f9": 0x78, "f10": 0x79, "f11": 0x7A, "f12": 0x7B,
    }


class WindowsBackend:
    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._gdip_token = ctypes.c_void_p()
        si = _GdiplusStartupInput(1, None, 0, 0)
        _gdiplus.GdiplusStartup(ctypes.byref(self._gdip_token), ctypes.byref(si), None)
        self._tmp_jpg = os.path.join(tempfile.gettempdir(), f"ghosthand_limb_{os.getpid()}.jpg")
        self.last_capture_ms = 0.0

    def display_size(self) -> tuple[int, int]:
        w = int(_user32.GetSystemMetrics(0))
        h = int(_user32.GetSystemMetrics(1))
        return max(1, w), max(1, h)

    def cursor_pos(self) -> tuple[int, int]:
        pt = ctypes.wintypes.POINT()
        _user32.GetCursorPos(ctypes.byref(pt))
        return int(pt.x), int(pt.y)

    def list_windows(self) -> list[dict[str, Any]]:
        rows: list[dict[str, Any]] = []
        WNDENUMPROC = ctypes.WINFUNCTYPE(ctypes.c_bool, ctypes.wintypes.HWND, ctypes.wintypes.LPARAM)

        def _cb(hwnd: int, _lp: int) -> bool:
            if not _user32.IsWindowVisible(hwnd):
                return True
            n = _user32.GetWindowTextLengthW(hwnd)
            if n <= 0:
                return True
            buf = ctypes.create_unicode_buffer(n + 1)
            _user32.GetWindowTextW(hwnd, buf, n + 1)
            title = buf.value.strip()
            if not title:
                return True
            rc = ctypes.wintypes.RECT()
            if not _user32.GetWindowRect(hwnd, ctypes.byref(rc)):
                return True
            w, h = rc.right - rc.left, rc.bottom - rc.top
            if w < 20 or h < 20:
                return True
            pid = ctypes.c_ulong(0)
            _user32.GetWindowThreadProcessId(hwnd, ctypes.byref(pid))
            rows.append({
                "window_id": int(hwnd),
                "pid": int(pid.value),
                "title": title,
                "bounds": {"x": int(rc.left), "y": int(rc.top), "w": int(w), "h": int(h)},
            })
            return True

        _user32.EnumWindows(WNDENUMPROC(_cb), 0)
        return rows

    def capture_jpeg(self, quality: int = 75) -> tuple[bytes, float]:
        with self._lock:
            t0 = time.perf_counter()
            w, h = self.display_size()
            hdc_scr = _user32.GetDC(0)
            hdc_mem = _gdi32.CreateCompatibleDC(hdc_scr)
            hbmp = _gdi32.CreateCompatibleBitmap(hdc_scr, w, h)
            old = _gdi32.SelectObject(hdc_mem, hbmp)
            try:
                _gdi32.BitBlt(hdc_mem, 0, 0, w, h, hdc_scr, 0, 0, 0x00CC0020)  # SRCCOPY
                gp_bmp = ctypes.c_void_p()
                rc = _gdiplus.GdipCreateBitmapFromHBITMAP(hbmp, None, ctypes.byref(gp_bmp))
                if rc != 0 or not gp_bmp.value:
                    raise RuntimeError(f"GdipCreateBitmapFromHBITMAP failed rc={rc}")
                try:
                    q = ctypes.c_ulong(int(quality))
                    params = _EncoderParameters()
                    params.Count = 1
                    params.Parameter[0].Guid = _GUID_QUALITY
                    params.Parameter[0].NumberOfValues = 1
                    params.Parameter[0].Type = 4  # EncoderParameterValueTypeLong
                    params.Parameter[0].Value = ctypes.cast(ctypes.byref(q), ctypes.c_void_p)
                    rc2 = _gdiplus.GdipSaveImageToFile(
                        gp_bmp,
                        ctypes.c_wchar_p(self._tmp_jpg),
                        ctypes.byref(_CLSID_JPEG),
                        ctypes.byref(params),
                    )
                    if rc2 != 0:
                        raise RuntimeError(f"GdipSaveImageToFile failed rc={rc2}")
                    with open(self._tmp_jpg, "rb") as f:
                        data = f.read()
                finally:
                    _gdiplus.GdipDisposeImage(gp_bmp)
            finally:
                _gdi32.SelectObject(hdc_mem, old)
                _gdi32.DeleteObject(hbmp)
                _gdi32.DeleteDC(hdc_mem)
                _user32.ReleaseDC(0, hdc_scr)
            ms = (time.perf_counter() - t0) * 1000.0
            self.last_capture_ms = round(ms, 2)
            return data, ms

    def _send_inputs(self, items: list[_INPUT]) -> None:
        arr = (_INPUT * len(items))(*items)
        _user32.SendInput(len(items), arr, ctypes.sizeof(_INPUT))

    def _move_abs(self, x: int, y: int) -> None:
        w, h = self.display_size()
        ax = int(round(max(0, min(x, w - 1)) * 65535.0 / max(1, w - 1)))
        ay = int(round(max(0, min(y, h - 1)) * 65535.0 / max(1, h - 1)))
        inp = _INPUT(type=0)
        inp.union.mi = _MOUSEINPUT(dx=ax, dy=ay, mouseData=0, dwFlags=0x8001, time=0, dwExtraInfo=None)
        self._send_inputs([inp])

    def act(self, body: dict[str, Any]) -> dict[str, Any]:
        action = str(body.get("action") or "click").lower()
        t0 = time.perf_counter()
        if action in ("click", "double_click", "right_click"):
            x, y = int(body["x"]), int(body["y"])
            self._move_abs(x, y)
            down = 0x0008 if action == "right_click" else 0x0002
            up = 0x0010 if action == "right_click" else 0x0004
            cnt = 2 if action == "double_click" else 1
            for i in range(cnt):
                m1 = _INPUT(type=0); m1.union.mi = _MOUSEINPUT(0, 0, 0, down, 0, None)
                m2 = _INPUT(type=0); m2.union.mi = _MOUSEINPUT(0, 0, 0, up, 0, None)
                self._send_inputs([m1, m2])
                if i + 1 < cnt:
                    time.sleep(0.03)
            return {"ok": True, "action": action, "x": x, "y": y, "dispatch_ms": round((time.perf_counter() - t0) * 1000, 3)}
        if action == "drag":
            x1, y1, x2, y2 = int(body["x1"]), int(body["y1"]), int(body["x2"]), int(body["y2"])
            self._move_abs(x1, y1)
            m1 = _INPUT(type=0); m1.union.mi = _MOUSEINPUT(0, 0, 0, 0x0002, 0, None)
            self._send_inputs([m1])
            for i in range(1, 13):
                self._move_abs(int(x1 + (x2 - x1) * i / 12), int(y1 + (y2 - y1) * i / 12))
                time.sleep(0.005)
            m2 = _INPUT(type=0); m2.union.mi = _MOUSEINPUT(0, 0, 0, 0x0004, 0, None)
            self._send_inputs([m2])
            return {"ok": True, "action": "drag", "dispatch_ms": round((time.perf_counter() - t0) * 1000, 3)}
        if action == "scroll":
            ticks = int(body.get("ticks") or -3)
            if body.get("x") is not None and body.get("y") is not None:
                self._move_abs(int(body["x"]), int(body["y"]))
            m = _INPUT(type=0); m.union.mi = _MOUSEINPUT(0, 0, ctypes.c_ulong(ticks * 120).value, 0x0800, 0, None)
            self._send_inputs([m])
            return {"ok": True, "action": "scroll", "ticks": ticks, "dispatch_ms": round((time.perf_counter() - t0) * 1000, 3)}
        if action in ("type", "type_text"):
            text = str(body.get("text") or "")
            items: list[_INPUT] = []
            for ch in text:
                code = ord(ch)
                k1 = _INPUT(type=1); k1.union.ki = _KEYBDINPUT(0, code, 0x0004, 0, None)  # KEYEVENTF_UNICODE
                k2 = _INPUT(type=1); k2.union.ki = _KEYBDINPUT(0, code, 0x0006, 0, None)  # UNICODE | KEYUP
                items.extend([k1, k2])
            if items:
                self._send_inputs(items)
            return {"ok": True, "action": "type", "chars": len(text), "dispatch_ms": round((time.perf_counter() - t0) * 1000, 3)}
        if action in ("key", "press_key", "hotkey"):
            keys = [str(k) for k in (body.get("keys") or [])] if action == "hotkey" else (
                [str(m) for m in (body.get("modifiers") or [])] + [str(body.get("key") or "")]
            )
            vks: list[int] = []
            for k in keys:
                kl = k.strip().lower()
                if kl in _WIN_VK:
                    vks.append(_WIN_VK[kl])
                elif len(kl) == 1:
                    vks.append(ord(kl.upper()))
            items = []
            for vk in vks:
                k1 = _INPUT(type=1); k1.union.ki = _KEYBDINPUT(vk, 0, 0, 0, None)
                items.append(k1)
            for vk in reversed(vks):
                k2 = _INPUT(type=1); k2.union.ki = _KEYBDINPUT(vk, 0, 0x0002, 0, None)
                items.append(k2)
            if items:
                self._send_inputs(items)
            return {"ok": True, "action": action, "keys": keys, "dispatch_ms": round((time.perf_counter() - t0) * 1000, 3)}
        if action == "focus":
            wid = int(body["window_id"])
            _user32.ShowWindow(wid, 9)  # SW_RESTORE
            _user32.SetForegroundWindow(wid)
            return {"ok": True, "action": "focus", "window_id": wid, "dispatch_ms": round((time.perf_counter() - t0) * 1000, 3)}
        if action == "launch":
            cmd = str(body.get("command") or "").strip()
            args = body.get("args")
            argv = [cmd] + [str(a) for a in args] if isinstance(args, list) and args else shlex.split(cmd, posix=False)
            p = subprocess.Popen(argv, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            return {"ok": True, "action": "launch", "pid": p.pid, "cmd": argv}
        raise ValueError(f"Unsupported Windows action: {action!r}")


# ===========================================================================
# macOS Native Backend (CoreGraphics ctypes + screencapture — ZERO deps!)
# ===========================================================================

if SYS == "Darwin":
    class _CGPoint(ctypes.Structure):
        _fields_ = [("x", ctypes.c_double), ("y", ctypes.c_double)]

    _MAC_KEYCODES: dict[str, int] = {
        "return": 36, "enter": 36, "ret": 36, "tab": 48, "space": 49,
        "backspace": 51, "bs": 51, "delete": 117, "del": 117,
        "escape": 53, "esc": 53, "left": 123, "right": 124, "down": 125, "up": 126,
        "a": 0, "s": 1, "d": 2, "f": 3, "h": 4, "g": 5, "z": 6, "x": 7, "c": 8, "v": 9,
        "b": 11, "q": 12, "w": 13, "e": 14, "r": 15, "y": 16, "t": 17,
        "1": 18, "2": 19, "3": 20, "4": 21, "6": 22, "5": 23, "=": 24, "9": 25, "7": 26,
        "-": 27, "8": 28, "0": 29, "o": 31, "u": 32, "i": 34, "p": 35, "l": 37, "j": 38,
        "k": 40, "n": 45, "m": 46,
    }


class MacBackend:
    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._cg = ctypes.CDLL("/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics")
        self._cf = ctypes.CDLL("/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation")
        self._cg.CGMainDisplayID.restype = ctypes.c_uint32
        self._cg.CGDisplayPixelsWide.argtypes = [ctypes.c_uint32]
        self._cg.CGDisplayPixelsWide.restype = ctypes.c_size_t
        self._cg.CGDisplayPixelsHigh.argtypes = [ctypes.c_uint32]
        self._cg.CGDisplayPixelsHigh.restype = ctypes.c_size_t
        self._cg.CGEventCreateMouseEvent.argtypes = [ctypes.c_void_p, ctypes.c_uint32, _CGPoint, ctypes.c_uint32]
        self._cg.CGEventCreateMouseEvent.restype = ctypes.c_void_p
        self._cg.CGEventCreateKeyboardEvent.argtypes = [ctypes.c_void_p, ctypes.c_uint16, ctypes.c_bool]
        self._cg.CGEventCreateKeyboardEvent.restype = ctypes.c_void_p
        self._cg.CGEventKeyboardSetUnicodeString.argtypes = [ctypes.c_void_p, ctypes.c_size_t, ctypes.POINTER(ctypes.c_uint16)]
        self._cg.CGEventSetFlags.argtypes = [ctypes.c_void_p, ctypes.c_uint64]
        self._cg.CGEventCreateScrollWheelEvent.argtypes = [ctypes.c_void_p, ctypes.c_uint32, ctypes.c_uint32, ctypes.c_int32]
        self._cg.CGEventCreateScrollWheelEvent.restype = ctypes.c_void_p
        self._cg.CGEventPost.argtypes = [ctypes.c_uint32, ctypes.c_void_p]
        self._cf.CFRelease.argtypes = [ctypes.c_void_p]
        self._tmp_jpg = os.path.join(tempfile.gettempdir(), f"ghosthand_mac_{os.getpid()}.jpg")
        self.last_capture_ms = 0.0

    def display_size(self) -> tuple[int, int]:
        did = self._cg.CGMainDisplayID()
        return max(1, int(self._cg.CGDisplayPixelsWide(did))), max(1, int(self._cg.CGDisplayPixelsHigh(did)))

    def list_windows(self) -> list[dict[str, Any]]:
        script = (
            'tell application "System Events" to get {name, unix id} of every process whose background only is false'
        )
        try:
            out = subprocess.check_output(["osascript", "-e", script], text=True, timeout=3).strip()
            parts = [p.strip() for p in out.split(",") if p.strip()]
            half = len(parts) // 2
            rows = []
            for i in range(half):
                try:
                    pid = int(parts[half + i])
                except Exception:
                    pid = 0
                rows.append({"window_id": pid, "pid": pid, "title": parts[i], "bounds": {"x": 0, "y": 0, "w": self.display_size()[0], "h": self.display_size()[1]}})
            return rows
        except Exception:
            return []

    def capture_jpeg(self, quality: int = 75) -> tuple[bytes, float]:
        with self._lock:
            t0 = time.perf_counter()
            proc = subprocess.run(
                ["/usr/sbin/screencapture", "-x", "-t", "jpg", self._tmp_jpg],
                capture_output=True, text=True, timeout=5,
            )
            if proc.returncode != 0 or not os.path.exists(self._tmp_jpg):
                raise RuntimeError(f"screencapture failed: {(proc.stderr or '').strip() or 'Screen Recording permission required'}")
            with open(self._tmp_jpg, "rb") as f:
                data = f.read()
            ms = (time.perf_counter() - t0) * 1000.0
            self.last_capture_ms = round(ms, 2)
            return data, ms

    def _post(self, ev: int | None) -> None:
        if ev:
            self._cg.CGEventPost(0, ev)
            self._cf.CFRelease(ev)

    def act(self, body: dict[str, Any]) -> dict[str, Any]:
        action = str(body.get("action") or "click").lower()
        t0 = time.perf_counter()
        if action in ("click", "double_click", "right_click"):
            pt = _CGPoint(float(body["x"]), float(body["y"]))
            down_t, up_t, btn = (3, 4, 1) if action == "right_click" else (1, 2, 0)
            self._post(self._cg.CGEventCreateMouseEvent(None, 5, pt, 0))
            cnt = 2 if action == "double_click" else 1
            for i in range(cnt):
                self._post(self._cg.CGEventCreateMouseEvent(None, down_t, pt, btn))
                self._post(self._cg.CGEventCreateMouseEvent(None, up_t, pt, btn))
                if i + 1 < cnt:
                    time.sleep(0.03)
            return {"ok": True, "action": action, "x": int(pt.x), "y": int(pt.y), "dispatch_ms": round((time.perf_counter() - t0) * 1000, 3)}
        if action == "scroll":
            ticks = int(body.get("ticks") or -3)
            self._post(self._cg.CGEventCreateScrollWheelEvent(None, 0, 1, ticks))
            return {"ok": True, "action": "scroll", "ticks": ticks, "dispatch_ms": round((time.perf_counter() - t0) * 1000, 3)}
        if action in ("type", "type_text"):
            text = str(body.get("text") or "")
            for ch in text:
                u16 = ch.encode("utf-16-le")
                arr = (ctypes.c_uint16 * (len(u16) // 2)).from_buffer_copy(u16)
                ev_d = self._cg.CGEventCreateKeyboardEvent(None, 0, True)
                self._cg.CGEventKeyboardSetUnicodeString(ev_d, len(arr), arr)
                self._post(ev_d)
                ev_u = self._cg.CGEventCreateKeyboardEvent(None, 0, False)
                self._cg.CGEventKeyboardSetUnicodeString(ev_u, len(arr), arr)
                self._post(ev_u)
            return {"ok": True, "action": "type", "chars": len(text), "dispatch_ms": round((time.perf_counter() - t0) * 1000, 3)}
        if action in ("key", "press_key", "hotkey"):
            keys = [str(k) for k in (body.get("keys") or [])] if action == "hotkey" else (
                [str(m) for m in (body.get("modifiers") or [])] + [str(body.get("key") or "")]
            )
            flags = 0
            key_code = 0
            for k in keys:
                kl = k.strip().lower()
                if kl in ("cmd", "command", "super", "meta"):
                    flags |= 0x100000
                elif kl in ("shift",):
                    flags |= 0x20000
                elif kl in ("ctrl", "control"):
                    flags |= 0x40000
                elif kl in ("alt", "option"):
                    flags |= 0x80000
                elif kl in _MAC_KEYCODES:
                    key_code = _MAC_KEYCODES[kl]
            ev_d = self._cg.CGEventCreateKeyboardEvent(None, key_code, True)
            if flags:
                self._cg.CGEventSetFlags(ev_d, flags)
            self._post(ev_d)
            ev_u = self._cg.CGEventCreateKeyboardEvent(None, key_code, False)
            if flags:
                self._cg.CGEventSetFlags(ev_u, flags)
            self._post(ev_u)
            return {"ok": True, "action": action, "keys": keys, "dispatch_ms": round((time.perf_counter() - t0) * 1000, 3)}
        if action == "launch":
            cmd = str(body.get("command") or "").strip()
            subprocess.Popen(["open", "-a", cmd], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            return {"ok": True, "action": "launch", "command": cmd}
        if action == "focus":
            title = str(body.get("title") or "").strip()
            if title:
                subprocess.run(["osascript", "-e", f'tell application "{title}" to activate'], timeout=3)
            return {"ok": True, "action": "focus", "title": title}
        raise ValueError(f"Unsupported macOS action: {action!r}")


def _make_backend() -> Any:
    if SYS == "Windows":
        return WindowsBackend()
    if SYS == "Darwin":
        return MacBackend()
    raise RuntimeError(f"ghosthand_limb.py is for Windows/macOS remote limbs; Linux uses ghosthand_daemon.py")


class _ThreadingHTTPServer(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True
    allow_reuse_address = True


def main() -> None:
    ap = argparse.ArgumentParser(description="Ghosthand Fleet Limb")
    ap.add_argument("--host", default="0.0.0.0")
    ap.add_argument("--port", type=int, default=DEFAULT_PORT)
    ap.add_argument("--token-file", required=True)
    args = ap.parse_args()

    token = open(args.token_file, encoding="utf-8").read().strip()
    if len(token) < 16:
        raise SystemExit("Refusing to start: token file must be >= 16 chars")
    backend = _make_backend()
    hostname = socket.gethostname()

    class Handler(http.server.BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, format: str, *a: Any) -> None:  # noqa: A002
            return

        def _auth_ok(self) -> bool:
            hdr = self.headers.get("Authorization") or ""
            return hdr == f"Bearer {token}"

        def _send_json(self, code: int, obj: Any) -> None:
            raw = json.dumps(obj).encode("utf-8")
            self.send_response(code)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(raw)))
            self.end_headers()
            self.wfile.write(raw)

        def do_GET(self) -> None:
            if not self._auth_ok():
                self._send_json(401, {"ok": False, "error": "unauthorized"})
                return
            path = self.path.split("?", 1)[0]
            if path == "/health":
                w, h = backend.display_size()
                self._send_json(200, {
                    "ok": True,
                    "hostname": hostname,
                    "os": SYS,
                    "width": w,
                    "height": h,
                    "last_capture_ms": backend.last_capture_ms,
                })
                return
            if path == "/windows":
                self._send_json(200, {"ok": True, "hostname": hostname, "windows": backend.list_windows()})
                return
            if path == "/frame.jpg":
                try:
                    jpg, ms = backend.capture_jpeg()
                    self.send_response(200)
                    self.send_header("Content-Type", "image/jpeg")
                    self.send_header("Content-Length", str(len(jpg)))
                    self.send_header("X-Capture-Ms", f"{ms:.2f}")
                    self.end_headers()
                    self.wfile.write(jpg)
                except Exception as err:
                    self._send_json(500, {"ok": False, "error": str(err)})
                return
            self._send_json(404, {"ok": False, "error": "not found"})

        def do_POST(self) -> None:
            if not self._auth_ok():
                self._send_json(401, {"ok": False, "error": "unauthorized"})
                return
            path = self.path.split("?", 1)[0]
            cl = int(self.headers.get("Content-Length") or 0)
            body = json.loads(self.rfile.read(cl).decode("utf-8")) if cl > 0 else {}
            if path == "/act":
                try:
                    self._send_json(200, backend.act(body))
                except Exception as err:
                    self._send_json(400, {"ok": False, "error": str(err)})
                return
            self._send_json(404, {"ok": False, "error": "not found"})

    srv = _ThreadingHTTPServer((args.host, args.port), Handler)
    print(f"Ghosthand Limb ({SYS} / {hostname}) listening on {args.host}:{args.port}", flush=True)
    srv.serve_forever()


if __name__ == "__main__":
    main()
