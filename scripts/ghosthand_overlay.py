#!/usr/bin/env python3
"""Ghosthand Full-Screen Native Overlay (`ghosthand_overlay.py`) — GTK3 + Cairo on GNOME Wayland/X11.

Covers the ENTIRE physical monitor (e.g. 4096x1152 49" ultrawide) — not just one window!

Two modes:
  1. `--mode hud` (default): 100% click-through transparent RGBA overlay floating over
     ALL apps on every workspace. Draws the live glowing eye-gaze / hand-pointing
     reticle, pinch-click ripple, and lime magnetic AT-SPI snap bounding box.
  2. `--mode calibrate`: Full-screen 9-point (3x3) eye-gaze calibration spanning the
     entire physical monitor (4%..96% X, 8%..92% Y) with a live annotated camera preview
     thumbnail so calibration maps 1:1 to all 49 inches.

Usage:
    python3 ghosthand_overlay.py --mode hud
    python3 ghosthand_overlay.py --mode calibrate
"""
from __future__ import annotations

import argparse
import json
import math
import mmap
import os
import signal
import struct
import threading
import time
import urllib.request
from typing import Any

import cairo
import gi

gi.require_version("Gtk", "3.0")
gi.require_version("Gdk", "3.0")
gi.require_version("GdkPixbuf", "2.0")
from gi.repository import Gdk, GdkPixbuf, GLib, Gtk  # noqa: E402

SIGHT_URL = os.environ.get("MODESTY_SIGHT_URL", "http://127.0.0.1:8769").rstrip("/")
GHOSTHAND_URL = os.environ.get("MODESTY_GHOSTHAND_URL", "http://127.0.0.1:8767").rstrip("/")
SHM_POINTER_PATH = "/dev/shm/ghosthand_sight_ptr"
SHM_POINTER_FMT = "<IffffBBHdd"
SHM_POINTER_SIZE = struct.calcsize(SHM_POINTER_FMT)
_SHM_SRC_NAMES = ("none", "gaze", "hand", "fused")
_SHM_GEST_NAMES = ("idle", "pointing", "pinch_hold", "pinch_click", "open_palm", "open_palm_stop", "double_blink")
_SHM_HAND_STATES = (
    "off", "idle", "gaze_jump", "glide", "freeze",
    "click", "drag", "right_click", "scroll", "clutch", "paused",
)

CAL_POINTS = [
    # 5x3 (15-point) super-ultrawide grid covering the outer 30% left, middle, and outer 30% right!
    (0.03, 0.08, "Top Far-Left"),
    (0.26, 0.08, "Top Mid-Left"),
    (0.50, 0.08, "Top Center"),
    (0.74, 0.08, "Top Mid-Right"),
    (0.97, 0.08, "Top Far-Right"),
    (0.03, 0.50, "Mid Far-Left"),
    (0.26, 0.50, "Mid Left"),
    (0.50, 0.50, "Center"),
    (0.74, 0.50, "Mid Right"),
    (0.97, 0.50, "Mid Far-Right"),
    (0.03, 0.92, "Bottom Far-Left"),
    (0.26, 0.92, "Bottom Mid-Left"),
    (0.50, 0.92, "Bottom Center"),
    (0.74, 0.92, "Bottom Mid-Right"),
    (0.97, 0.92, "Bottom Far-Right"),
]


def _http_json(url: str, body: dict[str, Any] | None = None, timeout: float = 0.35) -> dict[str, Any] | None:
    try:
        data = json.dumps(body).encode("utf-8") if body is not None else None
        headers = {"Content-Type": "application/json"} if data is not None else {}
        req = urllib.request.Request(url, data=data, headers=headers, method="POST" if data is not None else "GET")
        with urllib.request.urlopen(req, timeout=timeout) as r:
            return json.loads(r.read().decode("utf-8"))
    except Exception:
        return None


def _http_bytes(url: str, timeout: float = 0.4) -> bytes | None:
    try:
        with urllib.request.urlopen(url, timeout=timeout) as r:
            return r.read()
    except Exception:
        return None


def _apply_transparent_css() -> None:
    """Prevent GTK3 Adwaita dark theme from painting an opaque dark window background."""
    css = Gtk.CssProvider()
    css.load_from_data(b"window, window.background { background-color: transparent; background-image: none; }")
    screen = Gdk.Screen.get_default()
    if screen is not None:
        Gtk.StyleContext.add_provider_for_screen(screen, css, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION)


class FullscreenHudWindow(Gtk.Window):
    """Tiny 64x64 floating click-through RGBA reticle that glides across the whole monitor.

    Instead of covering the entire 4096x1152 desktop with a giant window (which can steal
    clicks/focus on GNOME Wayland/XWayland), this uses a tiny 64x64 override-redirect
    ring that repositions to (px-32, py-32) AND clears its X11 ShapeInput region so
    100% of mouse clicks, drags, and typing pass straight to every app with ZERO Alt-Tab!
    """

    RETICLE_BOX = 64

    def __init__(self) -> None:
        is_x11 = os.environ.get("GDK_BACKEND", "").lower() == "x11"
        super().__init__(type=Gtk.WindowType.POPUP if is_x11 else Gtk.WindowType.TOPLEVEL)
        self.set_title("Ghosthand Sight Reticle")
        self.set_decorated(False)
        self.set_app_paintable(True)
        self.set_keep_above(True)
        self.set_skip_taskbar_hint(True)
        self.set_skip_pager_hint(True)
        self.set_accept_focus(False)
        self.set_focus_on_map(False)
        self.set_type_hint(Gdk.WindowTypeHint.NOTIFICATION)
        self.stick()

        screen = self.get_screen()
        visual = screen.get_rgba_visual()
        if visual is not None:
            self.set_visual(visual)

        self._ptr_lock = threading.Lock()
        self._ptr: dict[str, Any] | None = None
        self._pinch_flash_until = 0.0
        self._focus_flash_until = 0.0
        self._stop = threading.Event()
        self._last_pos: tuple[int, int] | None = None
        self._last_move_ts = time.monotonic()
        self._shm_fd: int | None = None
        self._shm_mm: mmap.mmap | None = None

        self.connect("draw", self._on_draw)
        self.connect("realize", self._apply_click_through)
        self.connect("map-event", self._apply_click_through)
        self.connect("configure-event", self._apply_click_through)
        self.connect("destroy", self._on_destroy)

        display = Gdk.Display.get_default()
        mon = display.get_primary_monitor() or display.get_monitor(0)
        geo = mon.get_geometry()
        self._mon_x = geo.x
        self._mon_y = geo.y
        self._mon_w = geo.width
        self._mon_h = geo.height

        self.set_default_size(self.RETICLE_BOX, self.RETICLE_BOX)
        self.set_size_request(self.RETICLE_BOX, self.RETICLE_BOX)
        self.resize(self.RETICLE_BOX, self.RETICLE_BOX)
        self.move(self._mon_x + self._mon_w // 2 - self.RETICLE_BOX // 2, self._mon_y + self._mon_h // 2 - self.RETICLE_BOX // 2)

        self._open_shm()
        # Single clean 60Hz timer (never stack tick_callback + timeout_add or hide/show_all flicker!)
        GLib.timeout_add(16, self._tick_redraw)

    def _open_shm(self) -> None:
        if self._shm_mm is not None:
            return
        try:
            if os.path.exists(SHM_POINTER_PATH):
                fd = os.open(SHM_POINTER_PATH, os.O_RDONLY)
                self._shm_fd = fd
                self._shm_mm = mmap.mmap(fd, SHM_POINTER_SIZE, access=mmap.ACCESS_READ)
        except OSError:
            self._shm_fd = None
            self._shm_mm = None

    def _read_shm_ptr(self) -> dict[str, Any] | None:
        if self._shm_mm is None:
            self._open_shm()
            if self._shm_mm is None:
                return None
        for _ in range(3):
            raw = self._shm_mm[:SHM_POINTER_SIZE]
            seq1, nx, ny, conf, pinch, src_id, gest_id, flags, ts, pub_ts = struct.unpack(SHM_POINTER_FMT, raw)
            if seq1 & 1:
                continue
            seq2 = struct.unpack("<I", self._shm_mm[0:4])[0]
            if seq1 != seq2:
                continue
            fresh = bool(flags & 1) and ((time.monotonic() - pub_ts) <= 1.2)
            voice_state = "wake" if (flags & 4) else ("listening" if (flags & 2) else "idle")
            gest = _SHM_GEST_NAMES[gest_id] if gest_id < len(_SHM_GEST_NAMES) else "idle"
            if gest == "pinch_click":
                self._pinch_flash_until = time.monotonic() + 0.25
            elif gest == "double_blink":
                self._focus_flash_until = time.monotonic() + 0.35
            return {
                "nx": nx,
                "ny": ny,
                "confidence": conf,
                "pinch_strength": pinch,
                "source": _SHM_SRC_NAMES[src_id] if src_id < len(_SHM_SRC_NAMES) else "gaze",
                "gesture": gest,
                "fresh": fresh,
                "voice_state": voice_state,
                "ts": ts,
            }
        return None

    def _apply_click_through(self, *_args: Any) -> bool:
        gdk_win = self.get_window()
        if gdk_win is not None:
            empty = cairo.Region()
            gdk_win.input_shape_combine_region(empty, 0, 0)
            gdk_win.set_pass_through(True)
            self.input_shape_combine_region(empty)
        return False

    def _on_destroy(self, *_args: Any) -> None:
        self._stop.set()
        try:
            if self._shm_mm is not None:
                self._shm_mm.close()
        except Exception:
            pass
        try:
            if self._shm_fd is not None:
                os.close(self._shm_fd)
        except Exception:
            pass
        Gtk.main_quit()

    def _tick_redraw(self) -> bool:
        if self._stop.is_set():
            return False
        p = self._read_shm_ptr()
        if p is not None:
            self._ptr = p
        else:
            p = self._ptr
        if not p or not p.get("fresh"):
            # Paint transparent instead of hide()/show_all() unmap/remap which flickers on XWayland!
            self.queue_draw()
            return True
        px = int(round(max(0.0, min(1.0, float(p.get("nx", 0.5)))) * self._mon_w))
        py = int(round(max(0.0, min(1.0, float(p.get("ny", 0.5)))) * self._mon_h))
        half = self.RETICLE_BOX // 2
        tx = self._mon_x + max(0, min(self._mon_w - self.RETICLE_BOX, px - half))
        ty = self._mon_y + max(0, min(self._mon_h - self.RETICLE_BOX, py - half))
        if self._last_pos is None or abs(tx - self._last_pos[0]) >= 2 or abs(ty - self._last_pos[1]) >= 2:
            if self._last_pos is None or math.hypot(tx - self._last_pos[0], ty - self._last_pos[1]) > 18:
                self._last_move_ts = time.monotonic()
            self._last_pos = (tx, ty)
            self.move(tx, ty)
        self.queue_draw()
        return True

    def _on_draw(self, _widget: Gtk.Widget, cr: cairo.Context) -> bool:
        cr.set_operator(cairo.OPERATOR_SOURCE)
        cr.set_source_rgba(0.0, 0.0, 0.0, 0.0)
        cr.paint()
        cr.set_operator(cairo.OPERATOR_OVER)

        p = self._ptr
        if not p or not p.get("fresh"):
            return True

        cx = self.RETICLE_BOX * 0.5
        cy = self.RETICLE_BOX * 0.5
        src = str(p.get("source") or "gaze")
        vstate = str(p.get("voice_state") or "idle")
        now = time.monotonic()
        flashing = now < self._pinch_flash_until
        focus_flash = now < self._focus_flash_until
        # Dim gently when quietly reading (>1.8s still, idle voice) so it never clutters text
        still_s = now - self._last_move_ts
        alpha_mul = 0.42 if (vstate == "idle" and not flashing and not focus_flash and src == "gaze" and still_s > 1.8) else 1.0

        if flashing:
            r, g, b = 0.29, 0.87, 0.50
        elif focus_flash:
            r, g, b = 0.99, 0.80, 0.16
        elif vstate == "wake":
            r, g, b = 0.75, 0.42, 1.00
        elif vstate == "listening":
            r, g, b = 0.95, 0.98, 1.00
        elif src == "hand":
            r, g, b = 0.98, 0.75, 0.14
        elif src == "fused":
            r, g, b = 0.75, 0.52, 0.99
        else:
            r, g, b = 0.22, 0.74, 0.97

        pulse = 2.5 * math.sin(now * 9.0) if vstate in ("listening", "wake") else 0.0
        radius = (22.0 if (flashing or focus_flash) else 14.0) + pulse
        cr.set_source_rgba(r, g, b, 0.20 * alpha_mul)
        cr.arc(cx, cy, radius + 6.0, 0, 2 * math.pi)
        cr.fill()

        cr.set_source_rgba(r, g, b, 0.92 * alpha_mul)
        cr.set_line_width(2.8 if vstate != "idle" else 2.4)
        cr.arc(cx, cy, radius, 0, 2 * math.pi)
        cr.stroke()

        cr.set_source_rgba(r, g, b, 1.0 * alpha_mul)
        cr.arc(cx, cy, 3.0, 0, 2 * math.pi)
        cr.fill()

        return True


class FullscreenCalibratorWindow(Gtk.Window):
    """Full-screen 15-point (5x3) calibrator OR 1-point center Recenter bullseye."""

    def __init__(self, recenter_only: bool = False) -> None:
        super().__init__(type=Gtk.WindowType.TOPLEVEL)
        self._recenter_only = recenter_only
        self._points = [(0.50, 0.50, "Center")] if recenter_only else CAL_POINTS
        self.set_title("Ghosthand Sight Recenter" if recenter_only else "Ghosthand Sight 15-Point Calibration")
        self.set_decorated(False)
        self.set_app_paintable(True)
        self.set_keep_above(True)
        self.stick()

        screen = self.get_screen()
        visual = screen.get_rgba_visual()
        if visual is not None:
            self.set_visual(visual)

        self._idx = 0
        self._status = (
            "Look right at the center bullseye and press Space or Click (Esc cancels)"
            if recenter_only
            else "Aim cameras at your face (check green LOCK below), look at the dot, press Space, and keep looking until it moves (15 pts, Esc cancels)"
        )
        self._cam_status = "Checking cameras..."
        self._cam_both_ok = False
        self._ignore_until = 0.0
        self._done_at: float | None = None
        self._preview_pixbuf: GdkPixbuf.Pixbuf | None = None
        self._stop = threading.Event()

        if not recenter_only:
            _http_json(f"{SIGHT_URL}/calibrate/reset", {})

        self.add_events(Gdk.EventMask.BUTTON_PRESS_MASK | Gdk.EventMask.KEY_PRESS_MASK)
        self.connect("draw", self._on_draw)
        self.connect("button-press-event", self._on_click)
        self.connect("key-press-event", self._on_key)
        self.connect("destroy", self._on_destroy)

        display = Gdk.Display.get_default()
        mon = display.get_primary_monitor() or display.get_monitor(0)
        geo = mon.get_geometry()
        self.move(geo.x, geo.y)
        self.set_default_size(geo.width, geo.height)
        self.fullscreen()

        threading.Thread(target=self._preview_loop, daemon=True).start()
        GLib.timeout_add(60, self._tick)

    def _on_destroy(self, *_args: Any) -> None:
        self._stop.set()
        Gtk.main_quit()

    def _preview_loop(self) -> None:
        while not self._stop.is_set():
            h = _http_json(f"{SIGHT_URL}/health", timeout=0.25)
            if h:
                c0 = bool(h.get("face_cam0"))
                c1 = bool(h.get("face_cam1"))
                self._cam_both_ok = c0 and c1
                s0 = "BRIO 4K: LOCKED" if c0 else "BRIO 4K: NO FACE"
                s1 = "C920: LOCKED" if c1 else "C920: NO FACE"
                self._cam_status = f"{s0}   |   {s1}"
            jpg = _http_bytes(f"{SIGHT_URL}/preview.jpg", timeout=0.35)
            if jpg:
                try:
                    loader = GdkPixbuf.PixbufLoader.new_with_type("jpeg")
                    loader.write(jpg)
                    loader.close()
                    pb = loader.get_pixbuf()
                    if pb is not None:
                        aspect = pb.get_width() / float(max(1, pb.get_height()))
                        th = 200
                        tw = max(280, min(740, int(round(th * aspect))))
                        self._preview_pixbuf = pb.scale_simple(tw, th, GdkPixbuf.InterpType.BILINEAR)
                except Exception:
                    pass
            time.sleep(0.16)

    def _tick(self) -> bool:
        if self._stop.is_set():
            return False
        if self._done_at is not None and time.monotonic() >= self._done_at:
            self.destroy()
            return False
        self.queue_draw()
        return True

    def _capture_current(self) -> None:
        if self._done_at is not None or self._idx >= len(self._points) or time.monotonic() < self._ignore_until:
            return
        nx, ny, label = self._points[self._idx]
        if self._recenter_only:
            res = _http_json(f"{SIGHT_URL}/calibrate/recenter", {"nx": nx, "ny": ny}, timeout=1.0)
            if not res or not res.get("ok"):
                self._status = "⚠ No eyes detected (or calibrate first) — look at center & retry"
                self.queue_draw()
                return
            self._idx += 1
            self._status = "✓ Gaze recentered to exact screen center!"
            _http_json(f"{SIGHT_URL}/overlay/hud", {"enabled": True}, timeout=0.5)
            self._done_at = time.monotonic() + 0.9
            self.queue_draw()
            return
        res = _http_json(f"{SIGHT_URL}/calibrate/point", {"nx": nx, "ny": ny}, timeout=3.0)
        self._ignore_until = time.monotonic() + 0.3  # presses made meanwhile are not for the next dot
        if not res or not res.get("ok"):
            self._status = f"⚠ {(res or {}).get('error', 'No eyes detected — look at the dot and retry')}"
            self.queue_draw()
            return
        self._idx += 1
        if self._idx >= len(self._points):
            sol = _http_json(f"{SIGHT_URL}/calibrate/solve", {}, timeout=1.0)
            if sol and sol.get("ok"):
                # Error on left-out dots. The fit's own error always looks better than real use.
                best = sol["cam0"] if (sol.get("cam0") or {}).get("ok") else (sol.get("cam1") or {})
                ex, ey = (100.0 * float(best.get(k) or 0.0) for k in ("err_x", "err_y"))
                c0 = (sol.get("cam0") or {}).get("ok")
                c1 = (sol.get("cam1") or {}).get("ok")
                cams_lbl = "Dual-Cam" if (c0 and c1) else ("BRIO" if c0 else "Aux Cam")
                self._status = f"✓ {cams_lbl} calibration saved. Typical miss: {ex:.0f}% of the screen sideways, {ey:.0f}% up and down"
            else:
                self._status = f"⚠ Solve failed: {(sol or {}).get('error', 'unknown')}"
            self._done_at = time.monotonic() + 4.0
        else:
            _, _, nxt = self._points[self._idx]
            self._status = f"Point {self._idx + 1}/{len(self._points)} ({nxt}) — look at the glowing dot, press Space, keep looking until it moves"
        self.queue_draw()

    def _on_click(self, _w: Gtk.Widget, _ev: Gdk.EventButton) -> bool:
        self._capture_current()
        return True

    def _on_key(self, _w: Gtk.Widget, ev: Gdk.EventKey) -> bool:
        key = Gdk.keyval_name(ev.keyval) or ""
        if key == "Escape":
            self.destroy()
            return True
        if key in ("space", "Return", "KP_Enter"):
            self._capture_current()
            return True
        return False

    def _on_draw(self, _w: Gtk.Widget, cr: cairo.Context) -> bool:
        w = self.get_allocated_width()
        h = self.get_allocated_height()

        cr.set_operator(cairo.OPERATOR_SOURCE)
        cr.set_source_rgba(0.03, 0.05, 0.09, 0.86)
        cr.paint()
        cr.set_operator(cairo.OPERATOR_OVER)

        # Draw faint guide dots for all calibration targets
        for i, (gx, gy, _) in enumerate(self._points):
            px, py = gx * w, gy * h
            if i < self._idx:
                cr.set_source_rgba(0.29, 0.87, 0.50, 0.75)
                cr.arc(px, py, 8.0, 0, 2 * math.pi)
                cr.fill()
            elif i > self._idx:
                cr.set_source_rgba(0.6, 0.7, 0.85, 0.25)
                cr.arc(px, py, 6.0, 0, 2 * math.pi)
                cr.fill()

        # Active glowing dot
        if self._idx < len(self._points):
            nx, ny, _ = self._points[self._idx]
            px, py = nx * w, ny * h
            pulse = 22.0 + 4.0 * math.sin(time.monotonic() * 6.0)
            cr.set_source_rgba(0.22, 0.74, 0.97, 0.26)
            cr.arc(px, py, pulse + 10.0, 0, 2 * math.pi)
            cr.fill()
            cr.set_source_rgba(0.22, 0.74, 0.97, 0.95)
            cr.set_line_width(3.0)
            cr.arc(px, py, pulse, 0, 2 * math.pi)
            cr.stroke()
            cr.set_source_rgba(0.29, 0.87, 0.50, 1.0)
            cr.arc(px, py, 5.0, 0, 2 * math.pi)
            cr.fill()

        # Prompt banner at top-center
        cr.select_font_face("monospace", cairo.FONT_SLANT_NORMAL, cairo.FONT_WEIGHT_BOLD)
        cr.set_font_size(18.0)
        ext = cr.text_extents(self._status)
        bx = (w - ext.width) * 0.5
        by = 56.0
        cr.set_source_rgba(0.08, 0.12, 0.19, 0.92)
        cr.rectangle(bx - 18, by - ext.height - 10, ext.width + 36, ext.height + 20)
        cr.fill()
        cr.set_source_rgba(0.92, 0.96, 1.0, 1.0)
        cr.move_to(bx, by)
        cr.show_text(self._status)

        # Mini live camera preview + live dual-cam lock badge at bottom-center
        if self._preview_pixbuf is not None:
            pw = self._preview_pixbuf.get_width()
            ph = self._preview_pixbuf.get_height()
            cx = (w - pw) * 0.5
            cy = h - ph - 32.0
            # Camera lock status pill directly above preview
            cr.select_font_face("monospace", cairo.FONT_SLANT_NORMAL, cairo.FONT_WEIGHT_BOLD)
            cr.set_font_size(14.0)
            cext = cr.text_extents(self._cam_status)
            cbx = (w - cext.width) * 0.5
            cby = cy - 14.0
            cr.set_source_rgba(0.06, 0.10, 0.16, 0.92)
            cr.rectangle(cbx - 14, cby - cext.height - 6, cext.width + 28, cext.height + 14)
            cr.fill()
            if self._cam_both_ok:
                cr.set_source_rgba(0.29, 0.87, 0.50, 1.0)
            elif "LOCKED" in self._cam_status:
                cr.set_source_rgba(0.98, 0.75, 0.14, 1.0)
            else:
                cr.set_source_rgba(0.97, 0.44, 0.44, 1.0)
            cr.move_to(cbx, cby)
            cr.show_text(self._cam_status)

            Gdk.cairo_set_source_pixbuf(cr, self._preview_pixbuf, cx, cy)
            cr.paint()
            cr.set_source_rgba(0.22, 0.74, 0.97, 0.75)
            cr.set_line_width(2.0)
            cr.rectangle(cx, cy, pw, ph)
            cr.stroke()

        return True


class HandGesturePillWindow(Gtk.Window):
    """Sleek 228x38 click-through top-center pill that ONLY appears while your hand is raised."""

    PILL_W = 244
    PILL_H = 38
    _STYLE = {
        "gaze_jump":   ("GAZE ZONE LOCKED",   (0.22, 0.74, 0.97)),
        "glide":       ("FINE TUNE",          (0.98, 0.75, 0.14)),
        "freeze":      ("AIM LOCKED",         (0.38, 0.85, 0.98)),
        "click":       ("CLICK",              (0.29, 0.87, 0.50)),
        "drag":        ("DRAGGING",           (0.16, 0.86, 0.56)),
        "right_click": ("RIGHT CLICK",        (0.55, 0.58, 1.00)),
        "scroll":      ("2-FINGER SCROLL",    (0.75, 0.52, 0.99)),
        "clutch":      ("RE-AIM (LOOK+OPEN)", (0.64, 0.71, 0.80)),
        "paused":      ("HAND PAUSED",        (0.97, 0.44, 0.52)),
    }

    def __init__(self) -> None:
        is_x11 = os.environ.get("GDK_BACKEND", "").lower() == "x11"
        super().__init__(type=Gtk.WindowType.POPUP if is_x11 else Gtk.WindowType.TOPLEVEL)
        self.set_title("Ghosthand Hand Gesture Pill")
        self.set_decorated(False)
        self.set_app_paintable(True)
        self.set_keep_above(True)
        self.set_skip_taskbar_hint(True)
        self.set_skip_pager_hint(True)
        self.set_accept_focus(False)
        self.set_focus_on_map(False)
        if not is_x11:
            self.set_type_hint(Gdk.WindowTypeHint.NOTIFICATION)
        self.stick()

        screen = self.get_screen()
        visual = screen.get_rgba_visual()
        if visual is not None:
            self.set_visual(visual)

        self._stop = threading.Event()
        self._shm_fd: int | None = None
        self._shm_mm: mmap.mmap | None = None
        self._hand_state = "idle"
        self._voice_state = "idle"
        self._snap_locked = False
        self._looking_hologram = False
        self._visible_alpha = 0.0

        self.connect("draw", self._on_draw)
        self.connect("realize", self._apply_click_through)
        self.connect("map-event", self._apply_click_through)
        self.connect("configure-event", self._apply_click_through)
        self.connect("destroy", self._on_destroy)

        display = Gdk.Display.get_default()
        mon = display.get_primary_monitor() or display.get_monitor(0)
        geo = mon.get_geometry()
        self.set_default_size(self.PILL_W, self.PILL_H)
        self.set_size_request(self.PILL_W, self.PILL_H)
        self.resize(self.PILL_W, self.PILL_H)
        self.move(geo.x + (geo.width - self.PILL_W) // 2, geo.y + geo.height - self.PILL_H - 18)

        self._open_shm()
        GLib.timeout_add(20, self._tick)

    def _open_shm(self) -> None:
        if self._shm_mm is not None:
            return
        try:
            if os.path.exists(SHM_POINTER_PATH):
                fd = os.open(SHM_POINTER_PATH, os.O_RDONLY)
                self._shm_fd = fd
                self._shm_mm = mmap.mmap(fd, SHM_POINTER_SIZE, access=mmap.ACCESS_READ)
        except OSError:
            self._shm_fd = None
            self._shm_mm = None

    def _apply_click_through(self, *_args: Any) -> bool:
        gdk_win = self.get_window()
        if gdk_win is not None:
            empty = cairo.Region()
            gdk_win.input_shape_combine_region(empty, 0, 0)
            gdk_win.set_pass_through(True)
            self.input_shape_combine_region(empty)
        return False

    def _on_destroy(self, *_args: Any) -> None:
        self._stop.set()
        try:
            if self._shm_mm is not None:
                self._shm_mm.close()
        except Exception:
            pass
        try:
            if self._shm_fd is not None:
                os.close(self._shm_fd)
        except Exception:
            pass
        Gtk.main_quit()

    def _read_state(self) -> tuple[str, str, bool, bool]:
        if self._shm_mm is None:
            self._open_shm()
            if self._shm_mm is None:
                return "idle", "idle", False, False
        for _ in range(3):
            raw = self._shm_mm[:SHM_POINTER_SIZE]
            seq1, _nx, _ny, _conf, _pinch, _src, _gest, flags, _ts, pub_ts = struct.unpack(SHM_POINTER_FMT, raw)
            if seq1 & 1:
                continue
            seq2 = struct.unpack("<I", self._shm_mm[0:4])[0]
            if seq1 != seq2:
                continue
            if (time.monotonic() - pub_ts) > 1.2:
                return "idle", "idle", False, False
            hs_id = (flags >> 8) & 0x0F
            hs = _SHM_HAND_STATES[hs_id] if hs_id < len(_SHM_HAND_STATES) else "idle"
            vs = "wake" if (flags & 4) else ("listening" if (flags & 2) else "idle")
            snap = bool(flags & 16)
            holo = bool(flags & 32)
            return hs, vs, snap, holo
        return self._hand_state, self._voice_state, self._snap_locked, self._looking_hologram

    def _tick(self) -> bool:
        if self._stop.is_set():
            return False
        hs, vs, snap, holo = self._read_state()
        self._hand_state = hs
        self._voice_state = vs
        self._snap_locked = snap
        self._looking_hologram = holo
        active = (hs in self._STYLE) or (vs == "wake") or holo
        target_alpha = 1.0 if active else 0.0
        # Smooth fast fade-in / graceful fade-out
        prev = self._visible_alpha
        self._visible_alpha += (target_alpha - self._visible_alpha) * (0.45 if active else 0.22)
        if self._visible_alpha < 0.01:
            self._visible_alpha = 0.0
        if self._visible_alpha > 0.0 or prev > 0.0:
            self.queue_draw()
        return True

    def _on_draw(self, _widget: Gtk.Widget, cr: cairo.Context) -> bool:
        cr.set_operator(cairo.OPERATOR_SOURCE)
        cr.set_source_rgba(0.0, 0.0, 0.0, 0.0)
        cr.paint()
        cr.set_operator(cairo.OPERATOR_OVER)

        a = self._visible_alpha
        if a <= 0.01:
            return True

        if self._voice_state == "wake":
            label, (r, g, b) = "GHOSTHAND WAKE", (0.75, 0.42, 1.00)
        elif self._looking_hologram and self._hand_state not in self._STYLE:
            label = "HEARING YOU · MODESTY" if self._voice_state == "listening" else "LOOKING AT MODESTY"
            r, g, b = (0.24, 0.88, 0.98)
        else:
            label, (r, g, b) = self._STYLE.get(self._hand_state, ("HAND GLIDE", (0.98, 0.75, 0.14)))
            if self._snap_locked and self._hand_state in ("glide", "freeze"):
                label = f"{label} · SNAP"
                r, g, b = (0.52, 0.96, 0.36)

        w, h = float(self.PILL_W), float(self.PILL_H)
        rad = h * 0.5
        # Rounded obsidian glass pill
        cr.new_sub_path()
        cr.arc(w - rad, rad, rad - 1.5, -math.pi * 0.5, math.pi * 0.5)
        cr.arc(rad, rad, rad - 1.5, math.pi * 0.5, math.pi * 1.5)
        cr.close_path()
        cr.set_source_rgba(0.06, 0.09, 0.14, 0.88 * a)
        cr.fill_preserve()
        cr.set_source_rgba(r, g, b, 0.70 * a)
        cr.set_line_width(1.6)
        cr.stroke()

        # Glowing status dot
        cr.set_source_rgba(r, g, b, 0.28 * a)
        cr.arc(20.0, rad, 8.5, 0, 2 * math.pi)
        cr.fill()
        cr.set_source_rgba(r, g, b, 1.0 * a)
        cr.arc(20.0, rad, 4.5, 0, 2 * math.pi)
        cr.fill()

        # Crisp label
        cr.select_font_face("monospace", cairo.FONT_SLANT_NORMAL, cairo.FONT_WEIGHT_BOLD)
        cr.set_font_size(12.5)
        ext = cr.text_extents(label)
        cr.set_source_rgba(0.95, 0.97, 1.0, 0.96 * a)
        cr.move_to(35.0, rad + ext.height * 0.36)
        cr.show_text(label)
        return True


class HandCalibratorWindow(Gtk.Window):
    """User-paced full-screen Hand Calibration wizard (comfort box + open/closed pinch).

    Never auto-closes behind your back: press SPACE (or Click) to lock each step once your
    hand is in position, or press ESC to cancel anytime.
    """

    def __init__(self) -> None:
        super().__init__(type=Gtk.WindowType.TOPLEVEL)
        self.set_title("Ghosthand Hand Calibration")
        self.set_decorated(False)
        self.set_app_paintable(True)
        self.set_keep_above(True)

        screen = self.get_screen()
        visual = screen.get_rgba_visual()
        if visual is not None:
            self.set_visual(visual)

        self._stop = threading.Event()
        self._lock = threading.Lock()
        self._phase = "box"  # box -> open -> closed -> done
        self._capturing_until: float = 0.0
        self._done_at: float = 0.0
        self._summary_msg = ""

        self._hand_detected = False
        self._hand_xy: tuple[float, float] = (0.5, 0.5)
        self._pinch_dist = 0.0
        self._mid_pinch_dist = 0.0
        self._palm_scale = 0.14

        self._box_pts: list[tuple[float, float]] = []
        self._trail: list[tuple[float, float]] = []
        self._open_dists: list[float] = []
        self._open_mid_dists: list[float] = []
        self._closed_dists: list[float] = []
        self._palm_scales: list[float] = []
        self._open_med_est: float = 0.52

        self.connect("draw", self._on_draw)
        self.connect("key-press-event", self._on_key)
        self.connect("button-press-event", self._on_click)
        self.connect("destroy", self._on_destroy)
        self.add_events(Gdk.EventMask.KEY_PRESS_MASK | Gdk.EventMask.BUTTON_PRESS_MASK)
        self.fullscreen()

        _http_json(f"{SIGHT_URL}/calibrate/hand/start", {}, timeout=0.6)
        self._poll_thread = threading.Thread(target=self._poll_loop, daemon=True)
        self._poll_thread.start()
        GLib.timeout_add(33, self._tick)

    def _on_destroy(self, *_args: Any) -> None:
        self._stop.set()
        _http_json(f"{SIGHT_URL}/calibrate/hand/stop", {}, timeout=0.4)
        Gtk.main_quit()

    def _poll_loop(self) -> None:
        while not self._stop.is_set():
            h = _http_json(f"{SIGHT_URL}/health", timeout=0.35)
            if h and isinstance(h.get("hand_metrics"), dict):
                hm = h["hand_metrics"]
                det = bool(hm.get("hand_detected"))
                hx = hm.get("hand_nx")
                hy = hm.get("hand_ny")
                pdist = float(hm.get("pinch_dist") or 0.0)
                mpdist = float(hm.get("mid_pinch_dist") or 0.0)
                ps = float(hm.get("palm_scale") or 0.14)
                now = time.monotonic()
                with self._lock:
                    self._hand_detected = det and hx is not None and hy is not None and ps >= 0.06
                    if self._hand_detected:
                        self._hand_xy = (float(hx), float(hy))
                        self._pinch_dist = pdist
                        self._mid_pinch_dist = mpdist
                        self._palm_scale = ps
                        self._ingest_sample_locked(now)
            time.sleep(0.035)

    def _ingest_sample_locked(self, now: float) -> None:
        if self._phase == "box":
            self._box_pts.append(self._hand_xy)
            self._trail.append(self._hand_xy)
            if len(self._trail) > 120:
                self._trail = self._trail[-120:]
            self._palm_scales.append(self._palm_scale)
        elif self._phase == "open" and self._capturing_until > 0.0:
            if 0.22 <= self._pinch_dist <= 0.95:
                self._open_dists.append(self._pinch_dist)
            if 0.22 <= self._mid_pinch_dist <= 1.00:
                self._open_mid_dists.append(self._mid_pinch_dist)
            self._palm_scales.append(self._palm_scale)
            if now >= self._capturing_until and len(self._open_dists) >= 4:
                s = sorted(self._open_dists)
                self._open_med_est = s[len(s) // 2]
                self._capturing_until = 0.0
                self._phase = "closed"
        elif self._phase == "closed" and self._capturing_until > 0.0:
            if 0.02 <= self._pinch_dist <= 0.45:
                self._closed_dists.append(self._pinch_dist)
            if now >= self._capturing_until and len(self._closed_dists) >= 4:
                self._capturing_until = 0.0
                self._solve_locked(now)

    def _trigger_step_locked(self, now: float) -> None:
        if self._phase == "box":
            if len(self._box_pts) < 8:
                return
            self._phase = "open"
            self._capturing_until = 0.0
        elif self._phase == "open":
            if not self._hand_detected:
                return
            self._open_dists.clear()
            self._open_mid_dists.clear()
            self._capturing_until = now + 0.65
        elif self._phase == "closed":
            if not self._hand_detected:
                return
            self._closed_dists.clear()
            self._capturing_until = now + 0.65
        elif self._phase == "done":
            self._done_at = now

    def _solve_locked(self, now: float) -> None:
        self._phase = "done"
        payload = {
            "box_pts": [[round(x, 4), round(y, 4)] for x, y in self._box_pts],
            "open_pinch_dists": [round(v, 4) for v in self._open_dists],
            "open_mid_dists": [round(v, 4) for v in self._open_mid_dists],
            "closed_pinch_dists": [round(v, 4) for v in self._closed_dists],
            "palm_scales": [round(v, 4) for v in self._palm_scales],
        }
        res = _http_json(f"{SIGHT_URL}/calibrate/hand/solve", payload, timeout=1.0)
        if res and res.get("ok"):
            bw = int(round(float(res.get("box_w") or 0.4) * 100))
            bh = int(round(float(res.get("box_h") or 0.35) * 100))
            od = float(res.get("open_pinch_dist") or 0.52)
            cd = float(res.get("closed_pinch_dist") or 0.18)
            self._summary_msg = f"✓ Saved! Comfort box {bw}%×{bh}% · Open {od:.2f} → Pinch {cd:.2f} (Space/Esc to close)"
        else:
            self._summary_msg = "⚠ Could not save hand calibration — press Esc to exit"
        self._done_at = now + 3.0

    def _on_key(self, _w: Gtk.Widget, ev: Gdk.EventKey) -> bool:
        key = Gdk.keyval_name(ev.keyval) or ""
        if key == "Escape":
            self.destroy()
            return True
        if key in ("r", "R"):
            with self._lock:
                if self._phase == "box":
                    self._box_pts.clear()
                    self._trail.clear()
            return True
        if key in ("space", "Return", "KP_Enter"):
            with self._lock:
                self._trigger_step_locked(time.monotonic())
            return True
        return False

    def _on_click(self, _w: Gtk.Widget, _ev: Gdk.EventButton) -> bool:
        with self._lock:
            self._trigger_step_locked(time.monotonic())
        return True

    def _tick(self) -> bool:
        if self._stop.is_set():
            return False
        if self._done_at > 0.0 and time.monotonic() >= self._done_at:
            self.destroy()
            return False
        self.queue_draw()
        return True

    def _on_draw(self, _w: Gtk.Widget, cr: cairo.Context) -> bool:
        w = float(self.get_allocated_width())
        h = float(self.get_allocated_height())

        cr.set_operator(cairo.OPERATOR_SOURCE)
        cr.set_source_rgba(0.03, 0.05, 0.09, 0.88)
        cr.paint()
        cr.set_operator(cairo.OPERATOR_OVER)

        with self._lock:
            phase = self._phase
            det = self._hand_detected
            hx, hy = self._hand_xy
            pdist = self._pinch_dist
            open_med = self._open_med_est
            box_pts = list(self._box_pts)
            trail = list(self._trail)
            cap_until = self._capturing_until
            summary = self._summary_msg

        now = time.monotonic()
        capturing = cap_until > now
        if phase == "box":
            title = "HAND CALIBRATION · STEP 1/3 — COMFORT BOX"
            sub = "Sweep your hand to your comfortable LEFT, RIGHT, TOP & BOTTOM edges · Press SPACE when happy (R to clear)"
            prog = min(1.0, len(box_pts) / 40.0)
            accent = (0.22, 0.74, 0.97)
        elif phase == "open":
            title = "HAND CALIBRATION · STEP 2/3 — RELAXED OPEN HAND"
            sub = "CAPTURING OPEN BASELINE — hold still..." if capturing else "Hold your hand naturally open & relaxed (no pinch), then press SPACE"
            prog = (1.0 - max(0.0, cap_until - now) / 0.65) if capturing else 0.0
            accent = (0.98, 0.75, 0.14)
        elif phase == "closed":
            title = "HAND CALIBRATION · STEP 3/3 — PINCH & HOLD"
            sub = "CAPTURING PINCH — hold fingers together..." if capturing else "Pinch your THUMB + INDEX tips together cleanly, then press SPACE"
            prog = (1.0 - max(0.0, cap_until - now) / 0.65) if capturing else 0.0
            accent = (0.29, 0.87, 0.50)
        else:
            title = "HAND CALIBRATION COMPLETE"
            sub = summary
            prog = 1.0
            accent = (0.29, 0.87, 0.50)

        cr.select_font_face("monospace", cairo.FONT_SLANT_NORMAL, cairo.FONT_WEIGHT_BOLD)
        cr.set_font_size(22.0)
        ext = cr.text_extents(title)
        cr.set_source_rgba(accent[0], accent[1], accent[2], 1.0)
        cr.move_to((w - ext.width) * 0.5, 92.0)
        cr.show_text(title)

        cr.set_font_size(15.5)
        sext = cr.text_extents(sub)
        cr.set_source_rgba(0.90, 0.95, 1.0, 0.95)
        cr.move_to((w - sext.width) * 0.5, 128.0)
        cr.show_text(sub)

        cw, ch = min(760.0, w * 0.72), min(430.0, h * 0.55)
        cx, cy = (w - cw) * 0.5, (h - ch) * 0.5 + 12.0
        cr.set_source_rgba(0.06, 0.10, 0.16, 0.94)
        cr.rectangle(cx, cy, cw, ch)
        cr.fill()
        cr.set_source_rgba(accent[0], accent[1], accent[2], 0.65)
        cr.set_line_width(2.0)
        cr.rectangle(cx, cy, cw, ch)
        cr.stroke()

        cr.set_source_rgba(0.5, 0.65, 0.85, 0.12)
        cr.set_line_width(1.0)
        for frac in (0.25, 0.50, 0.75):
            cr.move_to(cx + cw * frac, cy)
            cr.line_to(cx + cw * frac, cy + ch)
            cr.move_to(cx, cy + ch * frac)
            cr.line_to(cx + cw, cy + ch * frac)
        cr.stroke()

        if box_pts:
            xs = [p[0] for p in box_pts]
            ys = [p[1] for p in box_pts]
            bx0, bx1 = min(xs), max(xs)
            by0, by1 = min(ys), max(ys)
            cr.set_source_rgba(0.29, 0.87, 0.50, 0.14)
            cr.rectangle(cx + bx0 * cw, cy + by0 * ch, max(4.0, (bx1 - bx0) * cw), max(4.0, (by1 - by0) * ch))
            cr.fill()
            cr.set_source_rgba(0.29, 0.87, 0.50, 0.85)
            cr.set_line_width(2.2)
            cr.rectangle(cx + bx0 * cw, cy + by0 * ch, max(4.0, (bx1 - bx0) * cw), max(4.0, (by1 - by0) * ch))
            cr.stroke()

        if len(trail) >= 2 and phase == "box":
            cr.set_source_rgba(0.22, 0.74, 0.97, 0.55)
            cr.set_line_width(2.5)
            cr.move_to(cx + trail[0][0] * cw, cy + trail[0][1] * ch)
            for tx, ty in trail[1:]:
                cr.line_to(cx + tx * cw, cy + ty * ch)
            cr.stroke()

        if det:
            px, py = cx + hx * cw, cy + hy * ch
            cr.set_source_rgba(accent[0], accent[1], accent[2], 0.28)
            cr.arc(px, py, 20.0, 0, 2 * math.pi)
            cr.fill()
            cr.set_source_rgba(accent[0], accent[1], accent[2], 1.0)
            cr.arc(px, py, 8.0, 0, 2 * math.pi)
            cr.fill()
        else:
            msg = "Raise your hand in camera view..."
            mext = cr.text_extents(msg)
            cr.set_source_rgba(0.98, 0.60, 0.42, 0.95)
            cr.move_to(cx + (cw - mext.width) * 0.5, cy + ch * 0.5)
            cr.show_text(msg)

        my = cy + ch + 28.0
        mw, mh = cw, 16.0
        cr.set_source_rgba(0.10, 0.15, 0.24, 0.95)
        cr.rectangle(cx, my, mw, mh)
        cr.fill()
        cr.set_source_rgba(accent[0], accent[1], accent[2], 0.95)
        cr.rectangle(cx, my, mw * max(0.0, min(1.0, prog)), mh)
        cr.fill()

        cr.set_font_size(13.5)
        info = f"Hand: {'LOCKED' if det else 'NOT SEEN'}   |   Thumb-Index Gap: {pdist:.2f} (open ref: {open_med:.2f})   |   SPACE: Capture/Next · R: Reset Box · ESC: Cancel"
        iext = cr.text_extents(info)
        cr.set_source_rgba(0.75, 0.84, 0.95, 0.90)
        cr.move_to((w - iext.width) * 0.5, my + 44.0)
        cr.show_text(info)
        return True


class CoachOverlayWindow(Gtk.Window):
    """Lightweight click-through on-screen coaching ring + risky-action countdown pill.

    Reads `/dev/shm/ghosthand_coach.json` and auto-exits immediately once `expires_at` passes
    or `clear: true` is written (0% idle CPU/compositor overhead).
    """

    COACH_W = 380
    COACH_H = 128
    PILL_W = 500
    PILL_H = 56
    RING_CX = 52.0
    RING_CY = 64.0

    def __init__(self, coach_file: str = "/dev/shm/ghosthand_coach.json") -> None:
        is_x11 = os.environ.get("GDK_BACKEND", "").lower() == "x11"
        super().__init__(type=Gtk.WindowType.POPUP if is_x11 else Gtk.WindowType.TOPLEVEL)
        self._coach_file = coach_file
        self.set_title("Ghosthand Coach Overlay")
        self.set_decorated(False)
        self.set_app_paintable(True)
        self.set_keep_above(True)
        self.set_skip_taskbar_hint(True)
        self.set_skip_pager_hint(True)
        self.set_accept_focus(False)
        self.set_focus_on_map(False)
        if not is_x11:
            self.set_type_hint(Gdk.WindowTypeHint.NOTIFICATION)
        self.stick()

        screen = self.get_screen()
        visual = screen.get_rgba_visual()
        if visual is not None:
            self.set_visual(visual)

        display = Gdk.Display.get_default()
        mon = display.get_primary_monitor() or display.get_monitor(0)
        geo = mon.get_geometry()
        self._geo_x, self._geo_y = geo.x, geo.y
        self._geo_w, self._geo_h = geo.width, geo.height

        self._state: dict[str, Any] = {}
        self._kind: str = ""
        self._last_pos: tuple[int, int] | None = None
        self._started_at: float = time.time()

        self.connect("draw", self._on_draw)
        self.connect("realize", self._apply_click_through)
        self.connect("map-event", self._apply_click_through)
        self.connect("configure-event", self._apply_click_through)
        self.connect("destroy", lambda *_: Gtk.main_quit())

        self.set_default_size(self.COACH_W, self.COACH_H)
        self.resize(self.COACH_W, self.COACH_H)
        self._read_and_position()
        GLib.timeout_add(33, self._tick)

    def _apply_click_through(self, *_args: Any) -> bool:
        gdk_win = self.get_window()
        if gdk_win is not None:
            try:
                gdk_win.input_shape_combine_region(cairo.Region(), 0, 0)
            except Exception:
                pass
        return False

    def _read_and_position(self) -> bool:
        try:
            with open(self._coach_file, "r", encoding="utf-8") as fh:
                data = json.load(fh)
        except Exception:
            return False
        if not isinstance(data, dict) or data.get("clear"):
            return False
        now = time.time()
        exp = float(data.get("expires_at") or 0.0)
        if exp <= now:
            return False
        self._state = data
        kind = str(data.get("kind") or "coach")
        if kind == "countdown":
            w, h = self.PILL_W, self.PILL_H
            wx = self._geo_x + (self._geo_w - w) // 2
            wy = self._geo_y + 28
        else:
            w, h = self.COACH_W, self.COACH_H
            tx = int(data.get("x") or (self._geo_w // 2))
            ty = int(data.get("y") or (self._geo_h // 2))
            wx = max(self._geo_x, min(self._geo_x + self._geo_w - w, tx - int(self.RING_CX)))
            wy = max(self._geo_y, min(self._geo_y + self._geo_h - h, ty - int(self.RING_CY)))
        if kind != self._kind:
            self._kind = kind
            self.set_size_request(w, h)
            self.resize(w, h)
        if self._last_pos != (wx, wy):
            self._last_pos = (wx, wy)
            self.move(wx, wy)
        return True

    def _tick(self) -> bool:
        if not self._read_and_position():
            self.destroy()
            return False
        self.queue_draw()
        return True

    @staticmethod
    def _rounded_rect(cr: cairo.Context, x: float, y: float, w: float, h: float, r: float) -> None:
        cr.new_sub_path()
        cr.arc(x + w - r, y + r, r, -math.pi / 2, 0)
        cr.arc(x + w - r, y + h - r, r, 0, math.pi / 2)
        cr.arc(x + r, y + h - r, r, math.pi / 2, math.pi)
        cr.arc(x + r, y + r, r, math.pi, 3 * math.pi / 2)
        cr.close_path()

    def _on_draw(self, _w: Gtk.Widget, cr: cairo.Context) -> bool:
        cr.set_operator(cairo.OPERATOR_SOURCE)
        cr.set_source_rgba(0.0, 0.0, 0.0, 0.0)
        cr.paint()
        cr.set_operator(cairo.OPERATOR_OVER)

        st = self._state
        if not st:
            return True
        now = time.time()
        rem = max(0.0, float(st.get("expires_at") or 0.0) - now)
        kind = str(st.get("kind") or "coach")
        label = str(st.get("label") or ("Action" if kind == "countdown" else "Click here"))

        if kind == "countdown":
            w, h = float(self.PILL_W), float(self.PILL_H)
            self._rounded_rect(cr, 2.0, 2.0, w - 4.0, h - 4.0, 14.0)
            cr.set_source_rgba(0.11, 0.06, 0.08, 0.94)
            cr.fill_preserve()
            pulse = 0.65 + 0.35 * math.sin(now * 9.0)
            cr.set_source_rgba(0.98, 0.36, 0.28, pulse)
            cr.set_line_width(2.4)
            cr.stroke()

            # Animated progress bar at bottom
            total = max(1.0, float(st.get("expires_at") or now) - float(st.get("ts") or self._started_at))
            frac = max(0.0, min(1.0, rem / total))
            cr.set_source_rgba(0.98, 0.45, 0.25, 0.90)
            self._rounded_rect(cr, 14.0, h - 9.0, max(6.0, (w - 28.0) * frac), 4.0, 2.0)
            cr.fill()

            # Warning dot + label
            cr.set_source_rgba(0.99, 0.55, 0.22, 1.0)
            cr.arc(26.0, 25.0, 6.5, 0, 2 * math.pi)
            cr.fill()

            cr.select_font_face("sans-serif", cairo.FONT_SLANT_NORMAL, cairo.FONT_WEIGHT_BOLD)
            cr.set_font_size(14.0)
            cr.set_source_rgba(1.0, 0.96, 0.94, 0.98)
            txt = f"{label[:46]}  ({int(math.ceil(rem))}s)"
            cr.move_to(42.0, 25.0)
            cr.show_text(txt)

            cr.set_font_size(11.0)
            cr.set_source_rgba(0.95, 0.72, 0.65, 0.90)
            cr.move_to(42.0, 41.0)
            cr.show_text("Say STOP or press Esc twice to cancel")
            return True

        # Coaching target ring + arrow + tooltip card
        cx, cy = self.RING_CX, self.RING_CY
        pulse = 5.0 * math.sin(now * 7.5)
        r_outer = 28.0 + pulse

        cr.set_source_rgba(0.18, 0.84, 0.96, 0.22)
        cr.arc(cx, cy, r_outer + 8.0, 0, 2 * math.pi)
        cr.fill()

        cr.set_source_rgba(0.22, 0.88, 0.62, 0.96)
        cr.set_line_width(3.2)
        cr.arc(cx, cy, r_outer, 0, 2 * math.pi)
        cr.stroke()

        cr.set_source_rgba(1.0, 1.0, 1.0, 0.98)
        cr.arc(cx, cy, 4.5, 0, 2 * math.pi)
        cr.fill()

        # Pointer arrow from tooltip to ring
        bx, by = 104.0, 32.0
        bw, bh = float(self.COACH_W) - bx - 8.0, 64.0
        cr.set_source_rgba(0.22, 0.88, 0.62, 0.95)
        cr.set_line_width(2.5)
        cr.move_to(bx, cy)
        cr.line_to(cx + 22.0, cy)
        cr.stroke()

        # Tooltip pill
        self._rounded_rect(cr, bx, by, bw, bh, 12.0)
        cr.set_source_rgba(0.06, 0.11, 0.18, 0.93)
        cr.fill_preserve()
        cr.set_source_rgba(0.22, 0.88, 0.62, 0.85)
        cr.set_line_width(1.8)
        cr.stroke()

        cr.select_font_face("sans-serif", cairo.FONT_SLANT_NORMAL, cairo.FONT_WEIGHT_BOLD)
        cr.set_font_size(11.0)
        cr.set_source_rgba(0.32, 0.92, 0.72, 0.95)
        cr.move_to(bx + 14.0, by + 22.0)
        cr.show_text("GHOSTHAND COACH")

        cr.set_font_size(14.0)
        cr.set_source_rgba(0.95, 0.98, 1.0, 0.98)
        cr.move_to(bx + 14.0, by + 44.0)
        cr.show_text(label[:34])
        return True


def main() -> None:
    ap = argparse.ArgumentParser(description="Ghosthand Full-Screen Native Overlay")
    ap.add_argument("--mode", choices=["hud", "pill", "coach", "calibrate", "recenter", "hand_calibrate"], default="hud")
    ap.add_argument("--coach-file", default="/dev/shm/ghosthand_coach.json")
    args = ap.parse_args()
    signal.signal(signal.SIGINT, lambda *_: Gtk.main_quit())
    signal.signal(signal.SIGTERM, lambda *_: Gtk.main_quit())

    _apply_transparent_css()
    if args.mode == "calibrate":
        win = FullscreenCalibratorWindow(recenter_only=False)
    elif args.mode == "recenter":
        win = FullscreenCalibratorWindow(recenter_only=True)
    elif args.mode == "hand_calibrate":
        win = HandCalibratorWindow()
    elif args.mode == "pill":
        win = HandGesturePillWindow()
    elif args.mode == "coach":
        win = CoachOverlayWindow(coach_file=args.coach_file)
    else:
        win = FullscreenHudWindow()
    win.show_all()
    Gtk.main()


if __name__ == "__main__":
    main()
