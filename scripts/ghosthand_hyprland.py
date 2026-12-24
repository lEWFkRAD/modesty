#!/usr/bin/env python3
"""Native Hyprland IPC (UNIX sockets .socket.sock / .socket2.sock) & Wayland /dev/uinput input driver.

Replaces X11-only window indexing and libXtst on Hyprland/Omarchy desktops:
  - Direct UNIX socket queries (~0.2-0.6 ms vs ~10 ms `hyprctl` subprocesses)
  - Event-driven cache invalidation via `.socket2.sock` (0 ms reads between window changes)
  - Logical HiDPI coordinate space (`3840x2400 @ scale=2` -> `1920x1200`)
  - Native Wayland input via `/dev/uinput` (`UinputAbsolutePointer` / `UinputRelativeMouse` / `UinputKeyboard`)
    with `wtype` fallback for non-ASCII Unicode text.
"""
from __future__ import annotations

import glob
import json
import os
import shutil
import socket
import subprocess
import threading
import time
from typing import Any


def find_hyprland_sockets(env: dict[str, str] | None = None) -> tuple[str | None, str | None]:
    """Locate Hyprland command (.socket.sock) and event (.socket2.sock) UNIX sockets."""
    env_map = os.environ if env is None else env
    rdir = (env_map.get("XDG_RUNTIME_DIR") or f"/run/user/{os.getuid()}").rstrip("/")
    sig = (env_map.get("HYPRLAND_INSTANCE_SIGNATURE") or "").strip()
    if sig:
        s1 = f"{rdir}/hypr/{sig}/.socket.sock"
        s2 = f"{rdir}/hypr/{sig}/.socket2.sock"
        if os.path.exists(s1):
            return s1, (s2 if os.path.exists(s2) else None)
    # Fallback: discover newest active Hyprland socket under $XDG_RUNTIME_DIR/hypr/
    cands = sorted(glob.glob(f"{rdir}/hypr/*/.socket.sock"), key=os.path.getmtime, reverse=True)
    for s1 in cands:
        s2 = s1.replace(".socket.sock", ".socket2.sock")
        return s1, (s2 if os.path.exists(s2) else None)
    return None, None


class HyprlandIPC:
    """Sub-millisecond direct UNIX socket Hyprland bridge with push-event cache invalidation."""

    _INVALIDATE_EVENTS = (
        "activewindow",
        "openwindow",
        "closewindow",
        "movewindow",
        "workspace",
        "focusedmon",
        "fullscreen",
        "changefloatingmode",
        "monitoradded",
        "monitorremoved",
    )

    def __init__(self, env: dict[str, str] | None = None, ttl_s: float = 1.5) -> None:
        self.env = dict(os.environ if env is None else env)
        self.ttl_s = float(ttl_s)
        self.sock_path, self.sock2_path = find_hyprland_sockets(self.env)
        self.available = bool(self.sock_path)
        self._lock = threading.Lock()
        self._clients_ts: float = 0.0
        self._clients_cache: list[dict[str, Any]] = []
        self._monitors_ts: float = 0.0
        self._monitors_cache: list[dict[str, Any]] = []
        self._active_win_cache: dict[str, Any] | None = None
        self._active_ts: float = 0.0
        self._display_wh: tuple[int, int] | None = None
        self._stop = threading.Event()
        self._ev_thread: threading.Thread | None = None
        if self.available and self.sock2_path:
            self._ev_thread = threading.Thread(target=self._event_loop, daemon=True, name="hypr-socket2")
            self._ev_thread.start()

    def _raw_query(self, cmd: str, timeout: float = 0.8) -> str:
        if not self.sock_path:
            return ""
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
            s.settimeout(timeout)
            s.connect(self.sock_path)
            s.sendall(cmd.encode("utf-8"))
            chunks: list[bytes] = []
            while True:
                data = s.recv(65536)
                if not data:
                    break
                chunks.append(data)
        return b"".join(chunks).decode("utf-8", errors="replace")

    def query_json(self, endpoint: str) -> Any:
        raw = self._raw_query(f"j/{endpoint}")
        if not raw:
            return None
        try:
            return json.loads(raw)
        except Exception:
            return None

    def dispatch(self, dispatcher: str, arg: str = "") -> tuple[bool, float, str]:
        t0 = time.perf_counter()
        cmd = f"dispatch {dispatcher} {arg}".strip() if arg else f"dispatch {dispatcher}"
        try:
            resp = self._raw_query(cmd).strip()
            self.invalidate()
            return (resp.lower() == "ok" or not resp.lower().startswith("err")), (time.perf_counter() - t0) * 1000.0, resp
        except Exception as err:
            return False, (time.perf_counter() - t0) * 1000.0, str(err)

    def invalidate(self) -> None:
        with self._lock:
            self._clients_ts = 0.0
            self._active_ts = 0.0

    def _event_loop(self) -> None:
        """Listen to Hyprland .socket2.sock push events so window/workspace caches stay instant & fresh."""
        while not self._stop.is_set():
            if not self.sock2_path or not os.path.exists(self.sock2_path):
                self._stop.wait(1.0)
                continue
            try:
                with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
                    s.settimeout(2.0)
                    s.connect(self.sock2_path)
                    buf = b""
                    while not self._stop.is_set():
                        try:
                            chunk = s.recv(4096)
                        except socket.timeout:
                            continue
                        if not chunk:
                            break
                        buf += chunk
                        while b"\n" in buf:
                            line_b, buf = buf.split(b"\n", 1)
                            line = line_b.decode("utf-8", errors="ignore")
                            ev = line.split(">>", 1)[0]
                            if ev in self._INVALIDATE_EVENTS:
                                with self._lock:
                                    self._clients_ts = 0.0
                                    self._active_ts = 0.0
                                    if ev in ("monitoradded", "monitorremoved"):
                                        self._monitors_ts = 0.0
                                        self._display_wh = None
            except Exception:
                self._stop.wait(0.5)

    def monitors(self, *, force_refresh: bool = False) -> list[dict[str, Any]]:
        if not self.available:
            return []
        now = time.monotonic()
        with self._lock:
            if not force_refresh and self._monitors_cache and (now - self._monitors_ts) <= 5.0:
                return list(self._monitors_cache)
        mons = self.query_json("monitors")
        if isinstance(mons, list):
            with self._lock:
                self._monitors_cache = mons
                self._monitors_ts = time.monotonic()
                self._display_wh = None
            return list(mons)
        return []

    def display_size(self) -> tuple[int, int]:
        """Logical desktop bounding box across active Hyprland monitors (e.g. 1920x1200 at scale=2)."""
        with self._lock:
            if self._display_wh is not None:
                return self._display_wh
        mons = self.monitors()
        max_x, max_y = 0, 0
        for m in mons:
            if m.get("disabled"):
                continue
            scale = float(m.get("scale") or 1.0)
            if scale <= 0:
                scale = 1.0
            pw, ph = int(m.get("width") or 0), int(m.get("height") or 0)
            transform = int(m.get("transform") or 0)
            if transform in (1, 3, 5, 7):
                pw, ph = ph, pw
            lw = int(round(pw / scale))
            lh = int(round(ph / scale))
            mx = int(m.get("x") or 0)
            my = int(m.get("y") or 0)
            max_x = max(max_x, mx + lw)
            max_y = max(max_y, my + lh)
        if max_x > 0 and max_y > 0:
            with self._lock:
                self._display_wh = (max_x, max_y)
            return max_x, max_y
        return 1920, 1080

    def active_workspace_id(self) -> int:
        for m in self.monitors():
            if m.get("focused"):
                aw = m.get("activeWorkspace")
                if isinstance(aw, dict) and aw.get("id") is not None:
                    return int(aw["id"])
        return 1

    def active_window(self, *, force_refresh: bool = False) -> dict[str, Any] | None:
        if not self.available:
            return None
        now = time.monotonic()
        with self._lock:
            if not force_refresh and self._active_win_cache is not None and (now - self._active_ts) <= self.ttl_s:
                return dict(self._active_win_cache)
        aw = self.query_json("activewindow")
        if isinstance(aw, dict) and aw.get("address"):
            norm = self._normalize_client(aw, active_addr=str(aw.get("address")), active_ws=self.active_workspace_id(), z_base=1000)
            with self._lock:
                self._active_win_cache = norm
                self._active_ts = time.monotonic()
            return dict(norm)
        return None

    @staticmethod
    def _normalize_client(c: dict[str, Any], *, active_addr: str, active_ws: int, z_base: int) -> dict[str, Any]:
        addr = str(c.get("address") or "")
        try:
            wid = int(addr, 16) if addr.startswith("0x") else 0
        except ValueError:
            wid = 0
        at = c.get("at") or [0, 0]
        sz = c.get("size") or [0, 0]
        ws_obj = c.get("workspace") if isinstance(c.get("workspace"), dict) else {}
        ws_id = int(ws_obj.get("id") or 0)
        ws_name = str(ws_obj.get("name") or ws_id)
        fhist = int(c.get("focusHistoryID") if c.get("focusHistoryID") is not None else 99)
        is_focused = bool(addr and addr == active_addr)
        is_on_screen = bool(c.get("mapped", True)) and not bool(c.get("hidden", False)) and (ws_id == active_ws)
        z_index = 10000 if is_focused else (max(1, z_base - fhist) + (500 if is_on_screen else 0))
        return {
            "window_id": wid,
            "address": addr,
            "pid": int(c.get("pid") or 0),
            "title": str(c.get("title") or ""),
            "app_name": str(c.get("class") or c.get("initialClass") or ""),
            "class": str(c.get("class") or ""),
            "workspace_id": ws_id,
            "workspace_name": ws_name,
            "floating": bool(c.get("floating", False)),
            "fullscreen": bool(c.get("fullscreen", 0)),
            "focused": is_focused,
            "is_on_screen": is_on_screen,
            "z_index": z_index,
            "bounds": {
                "x": int(at[0]) if len(at) >= 2 else 0,
                "y": int(at[1]) if len(at) >= 2 else 0,
                "w": int(sz[0]) if len(sz) >= 2 else 0,
                "h": int(sz[1]) if len(sz) >= 2 else 0,
            },
        }

    def list_windows(self, *, force_refresh: bool = False, active_workspace_only: bool = False) -> list[dict[str, Any]]:
        if not self.available:
            return []
        now = time.monotonic()
        with self._lock:
            if not force_refresh and self._clients_cache and (now - self._clients_ts) <= self.ttl_s:
                rows = list(self._clients_cache)
                return [w for w in rows if w.get("is_on_screen")] if active_workspace_only else rows
        clients = self.query_json("clients")
        aw = self.query_json("activewindow")
        active_addr = str(aw.get("address") or "") if isinstance(aw, dict) else ""
        active_ws = self.active_workspace_id()
        rows = []
        if isinstance(clients, list):
            for c in clients:
                if not isinstance(c, dict) or not c.get("mapped", True):
                    continue
                rows.append(self._normalize_client(c, active_addr=active_addr, active_ws=active_ws, z_base=200))
        with self._lock:
            self._clients_cache = rows
            self._clients_ts = time.monotonic()
        return [w for w in rows if w.get("is_on_screen")] if active_workspace_only else list(rows)

    def cursor_pos(self) -> tuple[int, int]:
        pos = self.query_json("cursorpos")
        if isinstance(pos, dict) and "x" in pos and "y" in pos:
            return int(pos["x"]), int(pos["y"])
        return 0, 0

    def focus_window(self, *, address: str | None = None, pid: int | None = None, title: str | None = None, app_class: str | None = None) -> float:
        if address:
            _, ms, _ = self.dispatch("focuswindow", f"address:{address}")
            return ms
        if pid:
            _, ms, _ = self.dispatch("focuswindow", f"pid:{int(pid)}")
            return ms
        if app_class:
            _, ms, _ = self.dispatch("focuswindow", f"class:^({app_class})$")
            return ms
        if title:
            # Match existing window first for exact address focus (handles cross-workspace switches too!)
            needle = title.strip().lower()
            for w in sorted(self.list_windows(), key=lambda x: int(x.get("z_index") or 0), reverse=True):
                if needle in str(w.get("title") or "").lower() or needle in str(w.get("app_name") or "").lower():
                    if w.get("address"):
                        _, ms, _ = self.dispatch("focuswindow", f"address:{w['address']}")
                        return ms
            _, ms, _ = self.dispatch("focuswindow", f"title:{title}")
            return ms
        return 0.0

    def close_window(self, address: str | None = None) -> tuple[bool, float]:
        if address:
            ok, ms, _ = self.dispatch("closewindow", f"address:{address}")
            return ok, ms
        ok, ms, _ = self.dispatch("killactive")
        return ok, ms

    def switch_workspace(self, target: str | int) -> tuple[bool, float]:
        ok, ms, _ = self.dispatch("workspace", str(target))
        return ok, ms

    def move_to_workspace(self, target: str | int) -> tuple[bool, float]:
        ok, ms, _ = self.dispatch("movetoworkspace", str(target))
        return ok, ms

    def exec_app(self, command: str) -> tuple[bool, float]:
        ok, ms, _ = self.dispatch("exec", command)
        return ok, ms

    def topology_summary(self, max_windows: int = 12) -> str:
        """Compact Hyprland window/workspace topology digest for VLM desktop awareness."""
        if not self.available:
            return ""
        wins = self.list_windows()
        if not wins:
            return ""
        cur_ws = self.active_workspace_id()
        dw, dh = self.display_size()
        lines = [f"Hyprland Desktop ({dw}x{dh} logical, active workspace={cur_ws}):"]
        ordered = sorted(wins, key=lambda w: (0 if w.get("focused") else (1 if w.get("is_on_screen") else 2), int(w.get("workspace_id") or 0), -int(w.get("z_index") or 0)))
        for w in ordered[:max_windows]:
            tag = "*ACTIVE*" if w.get("focused") else ("visible" if w.get("is_on_screen") else f"ws:{w.get('workspace_id')}")
            cls = str(w.get("app_name") or "?")[:24]
            ttl = str(w.get("title") or "")[:44]
            b = w.get("bounds") or {}
            lines.append(f"  [{tag}] ws={w.get('workspace_id')} {cls} \"{ttl}\" ({b.get('x',0)},{b.get('y',0)} {b.get('w',0)}x{b.get('h',0)})")
        return "\n".join(lines)

    def close(self) -> None:
        self._stop.set()


class WaylandDesktopInput:
    """Native Wayland input driver using `/dev/uinput` + Hyprland IPC (works on ALL Wayland & XWayland apps)."""

    def __init__(self, hypr: HyprlandIPC | None = None, env: dict[str, str] | None = None) -> None:
        self.hypr = hypr
        self.env = dict(os.environ if env is None else env)
        self._lock = threading.Lock()
        self._abs = None
        self._rel = None
        self._kbd = None
        self._wtype = shutil.which("wtype")
        self._wl_copy = shutil.which("wl-copy")
        self.available = os.access("/dev/uinput", os.W_OK)
        if self.available:
            try:
                from sight.uinput_io import UinputAbsolutePointer, UinputKeyboard, UinputRelativeMouse

                self._abs = UinputAbsolutePointer()
                self._rel = UinputRelativeMouse()
                self._kbd = UinputKeyboard()
            except Exception:
                self.available = False

    def _dims(self) -> tuple[int, int]:
        if self.hypr is not None and self.hypr.available:
            return self.hypr.display_size()
        return 1920, 1080

    def _to_norm(self, x: int, y: int) -> tuple[float, float]:
        dw, dh = self._dims()
        nx = max(0.0, min(1.0, float(x) / float(max(1, dw))))
        ny = max(0.0, min(1.0, float(y) / float(max(1, dh))))
        return nx, ny

    def cursor_pos(self) -> tuple[int, int]:
        if self.hypr is not None and self.hypr.available:
            return self.hypr.cursor_pos()
        return 0, 0

    def focus_window(self, window_id: int) -> float:
        if self.hypr is not None and self.hypr.available:
            return self.hypr.focus_window(address=hex(int(window_id)))
        return 0.0

    def move(self, x: int, y: int) -> float:
        t0 = time.perf_counter()
        if self._abs is not None:
            nx, ny = self._to_norm(x, y)
            self._abs.move(nx, ny, deadzone=0.0)
        return (time.perf_counter() - t0) * 1000.0

    def click(self, x: int, y: int, button: str = "left", count: int = 1) -> float:
        t0 = time.perf_counter()
        if self._abs is not None:
            nx, ny = self._to_norm(x, y)
            self._abs.move(nx, ny, deadzone=0.0)
            time.sleep(0.008)
            self._abs.click(button=button, count=count)
        return (time.perf_counter() - t0) * 1000.0

    def hold(self, x: int, y: int, button: str = "left", ms: int = 500) -> float:
        t0 = time.perf_counter()
        if self._abs is not None:
            nx, ny = self._to_norm(x, y)
            self._abs.move(nx, ny, deadzone=0.0)
            time.sleep(0.008)
            if button == "left":
                self._abs.set_left_button(True)
                time.sleep(max(0.05, min(int(ms), 5000) / 1000.0))
                self._abs.set_left_button(False)
            else:
                self._abs.click(button=button, count=1)
        return (time.perf_counter() - t0) * 1000.0

    def drag(self, x1: int, y1: int, x2: int, y2: int, steps: int = 12) -> float:
        t0 = time.perf_counter()
        if self._abs is not None:
            nx1, ny1 = self._to_norm(x1, y1)
            nx2, ny2 = self._to_norm(x2, y2)
            self._abs.move(nx1, ny1, deadzone=0.0)
            time.sleep(0.008)
            self._abs.set_left_button(True)
            n = max(2, int(steps))
            for i in range(1, n + 1):
                f = i / float(n)
                self._abs.move(nx1 + (nx2 - nx1) * f, ny1 + (ny2 - ny1) * f, deadzone=0.0)
                time.sleep(0.004)
            self._abs.set_left_button(False)
        return (time.perf_counter() - t0) * 1000.0

    def scroll(self, x: int, y: int, ticks: int) -> float:
        t0 = time.perf_counter()
        if self._abs is not None:
            nx, ny = self._to_norm(x, y)
            self._abs.move(nx, ny, deadzone=0.0)
            time.sleep(0.005)
        if self._rel is not None:
            self._rel.scroll_hires(int(ticks) * 120)
        return (time.perf_counter() - t0) * 1000.0

    def type_text(self, text: str) -> float:
        t0 = time.perf_counter()
        if not text:
            return 0.0
        # Prefer wtype for fast Wayland native Unicode typing (never touches clipboard),
        # falling back to /dev/uinput kernel keyboard.
        if self._wtype and ("\n" not in text and "\t" not in text):
            try:
                p = subprocess.run([self._wtype, "--", text], env=self.env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=3.0)
                if p.returncode == 0:
                    return (time.perf_counter() - t0) * 1000.0
            except Exception:
                pass
        if self._kbd is not None:
            self._kbd.type_text(text)
        return (time.perf_counter() - t0) * 1000.0

    _EXTRA_KEYCODES: dict[str, int] = {
        "f1": 59, "f2": 60, "f3": 61, "f4": 62, "f5": 63, "f6": 64,
        "f7": 65, "f8": 66, "f9": 67, "f10": 68, "f11": 87, "f12": 88,
        "insert": 110, "print": 99,
        "ctrl": 29, "control": 29, "control_l": 29, "control_r": 97,
        "shift": 42, "shift_l": 42, "shift_r": 54,
        "alt": 56, "alt_l": 56, "alt_r": 100,
        "super": 125, "super_l": 125, "meta": 125, "win": 125, "cmd": 125,
    }

    def press_key(self, key: str, modifiers: list[str] | None = None) -> float:
        t0 = time.perf_counter()
        if self._kbd is None:
            return 0.0
        k = key.strip().lower()
        kc = self._kbd._NAMED_KEYS.get(k) or self._EXTRA_KEYCODES.get(k)
        if kc is None and len(k) == 1 and k in self._kbd._CHAR_MAP:
            kc = self._kbd._CHAR_MAP[k][0]
        if kc is None:
            return (time.perf_counter() - t0) * 1000.0
        mod_codes: list[int] = []
        for m in modifiers or []:
            mc = self._EXTRA_KEYCODES.get(str(m).strip().lower())
            if mc is not None and mc not in mod_codes:
                mod_codes.append(mc)
        with self._kbd._lock:
            fd = self._kbd._ensure_open()
            if fd is not None:
                for mc in mod_codes:
                    self._kbd._emit(fd, self._kbd._EV_KEY, mc, 1)
                if mod_codes:
                    self._kbd._emit(fd, self._kbd._EV_SYN, self._kbd._SYN_REPORT, 0)
                self._kbd._emit(fd, self._kbd._EV_KEY, kc, 1)
                self._kbd._emit(fd, self._kbd._EV_SYN, self._kbd._SYN_REPORT, 0)
                self._kbd._emit(fd, self._kbd._EV_KEY, kc, 0)
                self._kbd._emit(fd, self._kbd._EV_SYN, self._kbd._SYN_REPORT, 0)
                for mc in reversed(mod_codes):
                    self._kbd._emit(fd, self._kbd._EV_KEY, mc, 0)
                if mod_codes:
                    self._kbd._emit(fd, self._kbd._EV_SYN, self._kbd._SYN_REPORT, 0)
        return (time.perf_counter() - t0) * 1000.0

    def hotkey(self, keys: list[str]) -> float:
        if not keys:
            return 0.0
        if len(keys) == 1:
            return self.press_key(keys[0])
        return self.press_key(keys[-1], modifiers=keys[:-1])

    def close(self) -> None:
        for dev in (self._abs, self._rel, self._kbd):
            if dev is not None:
                try:
                    dev.close()
                except Exception:
                    pass
