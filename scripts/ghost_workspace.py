#!/usr/bin/env python3
"""Ghost Workspace daemon (`ghost-workspace.service`).

Provides an isolated virtual X11 desktop (`Xvfb :99`, 1920x1080x24 + Openbox WM)
where Ghosthand (`cua-pointer` + Dexter-1-0.8B) can launch, arrange, and drive
multiple GUI applications at full 30 Hz speed without ever touching the user's
physical monitor, mouse cursor, or keyboard focus.

Exposes a loopback HTTP server (default 127.0.0.1:8767):
  GET  /            Live HTML preview viewer (auto-scaling MJPEG + window bar)
  GET  /stream.mjpg Live 20 FPS MJPEG stream via direct XGetImage + cv2
  GET  /frame.jpg   Single instant JPEG frame (~17 ms)
  GET  /health      JSON status (display, geometry, active windows, fps/capture_ms)
  GET  /windows     JSON list of top-level mapped X11 windows on :99
  POST /launch      Launch a GUI app inside :99 (JSON: {"command": "...", "args": [...]})
  POST /close       Close a window/PID launched inside :99 (JSON: {"pid": N} or {"all": true})
"""
from __future__ import annotations

import argparse
import ctypes
import http.server
import json
import os
import shlex
import shutil
import signal
import socketserver
import subprocess
import sys
import threading
import time
from typing import Any

import cv2
import numpy as np

_SCRIPTS_DIR = os.path.dirname(os.path.abspath(__file__))
if _SCRIPTS_DIR not in sys.path:
    sys.path.insert(0, _SCRIPTS_DIR)

try:
    from ghosthand_math import FastX11WindowIndex, ShmDisplayCapture
except Exception:
    FastX11WindowIndex = None  # type: ignore[assignment,misc]
    ShmDisplayCapture = None  # type: ignore[assignment,misc]

DEFAULT_DISPLAY = os.environ.get("GHOST_WORKSPACE_DISPLAY", ":99")
DEFAULT_WIDTH = int(os.environ.get("GHOST_WORKSPACE_WIDTH", "1920"))
DEFAULT_HEIGHT = int(os.environ.get("GHOST_WORKSPACE_HEIGHT", "1080"))
DEFAULT_HOST = os.environ.get("GHOST_WORKSPACE_HOST", "127.0.0.1")
DEFAULT_PORT = int(os.environ.get("GHOST_WORKSPACE_PORT", "8767"))


class _XImage(ctypes.Structure):
    _fields_ = [
        ("width", ctypes.c_int),
        ("height", ctypes.c_int),
        ("xoffset", ctypes.c_int),
        ("format", ctypes.c_int),
        ("data", ctypes.c_void_p),
        ("byte_order", ctypes.c_int),
        ("bitmap_unit", ctypes.c_int),
        ("bitmap_bit_order", ctypes.c_int),
        ("bitmap_pad", ctypes.c_int),
        ("depth", ctypes.c_int),
        ("bytes_per_line", ctypes.c_int),
        ("bits_per_pixel", ctypes.c_int),
        ("red_mask", ctypes.c_ulong),
        ("green_mask", ctypes.c_ulong),
        ("blue_mask", ctypes.c_ulong),
    ]


class _XWindowAttributes(ctypes.Structure):
    _fields_ = [
        ("x", ctypes.c_int),
        ("y", ctypes.c_int),
        ("width", ctypes.c_int),
        ("height", ctypes.c_int),
        ("border_width", ctypes.c_int),
        ("depth", ctypes.c_int),
        ("visual", ctypes.c_void_p),
        ("root", ctypes.c_ulong),
        ("c_class", ctypes.c_int),
        ("bit_gravity", ctypes.c_int),
        ("win_gravity", ctypes.c_int),
        ("backing_store", ctypes.c_int),
        ("backing_planes", ctypes.c_ulong),
        ("backing_pixel", ctypes.c_ulong),
        ("save_under", ctypes.c_int),
        ("colormap", ctypes.c_ulong),
        ("map_installed", ctypes.c_int),
        ("map_state", ctypes.c_int),
        ("all_event_masks", ctypes.c_long),
        ("your_event_mask", ctypes.c_long),
        ("do_not_propagate_mask", ctypes.c_long),
        ("override_redirect", ctypes.c_int),
        ("screen", ctypes.c_void_p),
    ]


_XERR_FUNC = ctypes.CFUNCTYPE(ctypes.c_int, ctypes.c_void_p, ctypes.c_void_p)


def _ignore_x11_error(_dpy: Any, _ev: Any) -> int:
    return 0


_XERR_CB = _XERR_FUNC(_ignore_x11_error)


class GhostWorkspace:
    def __init__(self, display: str, width: int, height: int) -> None:
        self.display = display
        self.width = width
        self.height = height
        self.lock = threading.Lock()
        self.xvfb_proc: subprocess.Popen[bytes] | None = None
        self.wm_proc: subprocess.Popen[bytes] | None = None
        self.launched: dict[int, dict[str, Any]] = {}
        self.last_capture_ms = 0.0

        self.x11 = ctypes.CDLL("libX11.so.6")
        self.x11.XSetErrorHandler.argtypes = [_XERR_FUNC]
        self.x11.XSetErrorHandler.restype = ctypes.c_void_p
        self.x11.XSetErrorHandler(_XERR_CB)
        self.x11.XOpenDisplay.argtypes = [ctypes.c_char_p]
        self.x11.XOpenDisplay.restype = ctypes.c_void_p
        self.x11.XCloseDisplay.argtypes = [ctypes.c_void_p]
        self.x11.XDefaultRootWindow.argtypes = [ctypes.c_void_p]
        self.x11.XDefaultRootWindow.restype = ctypes.c_ulong
        self.x11.XGetImage.argtypes = [
            ctypes.c_void_p, ctypes.c_ulong, ctypes.c_int, ctypes.c_int,
            ctypes.c_uint, ctypes.c_uint, ctypes.c_ulong, ctypes.c_int,
        ]
        self.x11.XGetImage.restype = ctypes.POINTER(_XImage)
        self.x11.XDestroyImage.argtypes = [ctypes.POINTER(_XImage)]
        self.x11.XGetWindowAttributes.argtypes = [
            ctypes.c_void_p, ctypes.c_ulong, ctypes.POINTER(_XWindowAttributes)
        ]
        self.dpy: int | None = None
        self.root: int = 0
        self.shm_capture: Any = None

    def child_env(self) -> dict[str, str]:
        env = os.environ.copy()
        env.pop("WAYLAND_DISPLAY", None)
        env.pop("XAUTHORITY", None)
        env["DISPLAY"] = self.display
        env["GDK_BACKEND"] = "x11"
        env["QT_QPA_PLATFORM"] = "xcb"
        env["XDG_SESSION_TYPE"] = "x11"
        return env

    def start(self) -> None:
        # Reuse an already-running X display if present; otherwise spawn Xvfb.
        dpy = self.x11.XOpenDisplay(self.display.encode())
        if not dpy:
            self.xvfb_proc = subprocess.Popen(
                [
                    "Xvfb",
                    self.display,
                    "-screen",
                    "0",
                    f"{self.width}x{self.height}x24",
                    "-ac",
                    "+extension",
                    "RANDR",
                    "+extension",
                    "XTEST",
                ],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            deadline = time.monotonic() + 5.0
            while time.monotonic() < deadline:
                dpy = self.x11.XOpenDisplay(self.display.encode())
                if dpy:
                    break
                time.sleep(0.1)
        if not dpy:
            raise RuntimeError(f"Failed to start or connect to Xvfb on {self.display}")
        self.dpy = dpy
        self.root = self.x11.XDefaultRootWindow(dpy)
        self.fast_win_index = FastX11WindowIndex(display=self.display, ttl_s=0.35) if FastX11WindowIndex is not None else None
        if ShmDisplayCapture is not None:
            try:
                self.shm_capture = ShmDisplayCapture(self.display, self.width, self.height)
            except Exception:
                self.shm_capture = None

        env = self.child_env()
        # Set clean obsidian backdrop
        try:
            subprocess.run(["xsetroot", "-solid", "#0b1020"], env=env, timeout=3, check=False)
        except Exception:
            pass
        # Start Openbox window manager if available
        try:
            self.wm_proc = subprocess.Popen(
                ["openbox", "--sm-disable"],
                env=env,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
        except FileNotFoundError:
            self.wm_proc = None

    def stop(self) -> None:
        for pid in list(self.launched.keys()):
            try:
                os.kill(pid, signal.SIGTERM)
            except OSError:
                pass
        self.launched.clear()
        for proc in (self.wm_proc, self.xvfb_proc):
            if proc is not None and proc.poll() is None:
                try:
                    proc.terminate()
                    proc.wait(timeout=2.0)
                except Exception:
                    try:
                        proc.kill()
                    except Exception:
                        pass
        if self.shm_capture is not None:
            try:
                self.shm_capture.close()
            except Exception:
                pass
            self.shm_capture = None
        if self.dpy:
            try:
                self.x11.XCloseDisplay(self.dpy)
            except Exception:
                pass
            self.dpy = None

    def capture_jpeg(self, quality: int = 80) -> tuple[bytes, float]:
        if self.shm_capture is not None:
            data, elapsed_ms = self.shm_capture.grab_jpeg_only(quality=quality)
            self.last_capture_ms = round(elapsed_ms, 2)
            return data, elapsed_ms
        with self.lock:
            if not self.dpy:
                raise RuntimeError("Ghost workspace display not initialized")
            t0 = time.perf_counter()
            img_ptr = self.x11.XGetImage(
                self.dpy, self.root, 0, 0, self.width, self.height, 0xFFFFFFFF, 2
            )
            if not img_ptr:
                raise RuntimeError("XGetImage failed on ghost workspace")
            try:
                im = img_ptr.contents
                w, h, bpl = im.width, im.height, im.bytes_per_line
                raw = ctypes.string_at(im.data, bpl * h)
                arr = np.frombuffer(raw, dtype=np.uint8).reshape((h, bpl // 4, 4))[:, :w, :3]
                ok, jpg = cv2.imencode(".jpg", arr, [cv2.IMWRITE_JPEG_QUALITY, int(quality)])
                if not ok:
                    raise RuntimeError("cv2.imencode failed")
                data = jpg.tobytes()
            finally:
                self.x11.XDestroyImage(img_ptr)
            elapsed_ms = (time.perf_counter() - t0) * 1000.0
            self.last_capture_ms = round(elapsed_ms, 2)
            return data, elapsed_ms

    def list_windows(self) -> list[dict[str, Any]]:
        fwi = getattr(self, "fast_win_index", None)
        if fwi is not None:
            try:
                rows = fwi.list_windows()
                return [
                    {
                        "window_id": r["window_id"],
                        "pid": r["pid"],
                        "title": r["title"],
                        "bounds": {
                            "x": r["bounds"]["x"],
                            "y": r["bounds"]["y"],
                            "width": r["bounds"]["w"],
                            "height": r["bounds"]["h"],
                        },
                    }
                    for r in rows
                ]
            except Exception:
                pass
        env = self.child_env()
        try:
            ids_raw = subprocess.check_output(
                ["xdotool", "search", "--onlyvisible", "--name", ".*"],
                env=env,
                text=True,
                stderr=subprocess.DEVNULL,
                timeout=3,
            )
        except Exception:
            ids_raw = ""
        windows: list[dict[str, Any]] = []
        seen: set[int] = set()
        for line in ids_raw.splitlines():
            line = line.strip()
            if not line.isdigit():
                continue
            wid = int(line)
            if wid in seen:
                continue
            seen.add(wid)
            try:
                title = subprocess.check_output(
                    ["xdotool", "getwindowname", str(wid)], env=env, text=True, stderr=subprocess.DEVNULL, timeout=1
                ).strip()
            except Exception:
                title = ""
            try:
                pid_s = subprocess.check_output(
                    ["xdotool", "getwindowpid", str(wid)], env=env, text=True, stderr=subprocess.DEVNULL, timeout=1
                ).strip()
                pid = int(pid_s) if pid_s.isdigit() else 0
            except Exception:
                pid = 0
            geom: dict[str, int] = {"x": 0, "y": 0, "width": 0, "height": 0}
            try:
                gout = subprocess.check_output(
                    ["xdotool", "getwindowgeometry", "--shell", str(wid)],
                    env=env,
                    text=True,
                    stderr=subprocess.DEVNULL,
                    timeout=1,
                )
                for gl in gout.splitlines():
                    if "=" in gl:
                        k, v = gl.split("=", 1)
                        if k == "X":
                            geom["x"] = int(v)
                        elif k == "Y":
                            geom["y"] = int(v)
                        elif k == "WIDTH":
                            geom["width"] = int(v)
                        elif k == "HEIGHT":
                            geom["height"] = int(v)
            except Exception:
                pass
            if geom["width"] < 20 or geom["height"] < 20:
                continue
            if pid == 0 and not title:
                continue
            windows.append(
                {
                    "window_id": wid,
                    "pid": pid,
                    "title": title,
                    "bounds": geom,
                }
            )
        return windows

    def launch(self, command: str, args: list[str] | None = None) -> dict[str, Any]:
        cmd = [command] + [str(a) for a in (args or [])] if args else shlex.split(command)
        if not cmd:
            raise ValueError("command must be non-empty")
        # Prevent D-Bus single-instance gnome-terminal from hijacking onto Wayland :0 instead of :99.
        if os.path.basename(cmd[0]) in ("gnome-terminal", "terminal") and shutil.which("alacritty"):
            cmd = ["alacritty"] + cmd[1:]
        env = self.child_env()
        proc = subprocess.Popen(
            cmd,
            env=env,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            start_new_session=True,
        )
        rec = {"pid": proc.pid, "cmd": cmd, "started_at": time.time()}
        self.launched[proc.pid] = rec
        return rec

    def close(self, *, pid: int | None = None, close_all: bool = False) -> dict[str, Any]:
        closed: list[int] = []
        targets = list(self.launched.keys()) if close_all else ([pid] if pid else [])
        for p in targets:
            try:
                os.kill(int(p), signal.SIGTERM)
                closed.append(int(p))
            except OSError:
                pass
            self.launched.pop(int(p), None)
        return {"closed_pids": closed}


VIEWER_HTML = """<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>Ghosthand Workspace (:99)</title>
<style>
  body { margin: 0; background: #070b14; color: #e6eefc; font-family: system-ui, sans-serif; display: flex; flex-direction: column; height: 100vh; }
  header { display: flex; align-items: center; justify-content: space-between; padding: 10px 18px; background: #0f1629; border-bottom: 1px solid #243254; font-size: 14px; }
  .pill { background: #102a38; color: #39e6c3; border: 1px solid #39e6c3; border-radius: 999px; padding: 3px 10px; font-weight: 600; font-size: 12px; }
  main { flex: 1; display: flex; align-items: center; justify-content: center; overflow: hidden; padding: 12px; }
  img { max-width: 100%; max-height: 100%; border-radius: 10px; border: 1px solid #263558; box-shadow: 0 12px 40px rgba(0,0,0,0.6); }
  #wins { color: #8fa3c8; font-size: 13px; }
</style>
</head>
<body>
<header>
  <div><strong>GHOSTHAND WORKSPACE</strong> <span class="pill">LIVE &bull; DISPLAY :99 (1920&times;1080)</span></div>
  <div id="wins">loading windows...</div>
</header>
<main><img src="/stream.mjpg" alt="Ghosthand Workspace Live Stream"></main>
<script>
async function poll() {
  try {
    const r = await fetch('/health');
    const d = await r.json();
    const names = (d.windows || []).map(w => w.title || ('pid ' + w.pid));
    document.getElementById('wins').textContent = (names.length ? names.join(' | ') : 'idle (no windows)') + '  •  ' + d.last_capture_ms + ' ms/frame';
  } catch (e) {}
}
poll(); setInterval(poll, 2000);
</script>
</body>
</html>
"""


class ThreadingHTTPServer(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True
    allow_reuse_address = True


def make_handler(ws: GhostWorkspace):
    class Handler(http.server.BaseHTTPRequestHandler):
        def log_message(self, format: str, *args: Any) -> None:  # noqa: A002
            pass

        def _send_json(self, code: int, obj: Any) -> None:
            raw = json.dumps(obj).encode("utf-8")
            self.send_response(code)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(raw)))
            self.end_headers()
            self.wfile.write(raw)

        def do_GET(self) -> None:
            if self.path in ("/", "/index.html"):
                raw = VIEWER_HTML.encode("utf-8")
                self.send_response(200)
                self.send_header("Content-Type", "text/html; charset=utf-8")
                self.send_header("Content-Length", str(len(raw)))
                self.end_headers()
                self.wfile.write(raw)
                return
            if self.path == "/health":
                self._send_json(
                    200,
                    {
                        "ok": True,
                        "service": "ghost-workspace",
                        "display": ws.display,
                        "width": ws.width,
                        "height": ws.height,
                        "last_capture_ms": ws.last_capture_ms,
                        "windows": ws.list_windows(),
                        "viewer_url": f"http://{DEFAULT_HOST}:{DEFAULT_PORT}/",
                    },
                )
                return
            if self.path == "/windows":
                self._send_json(200, {"display": ws.display, "windows": ws.list_windows()})
                return
            if self.path == "/frame.jpg":
                try:
                    jpg, ms = ws.capture_jpeg(quality=85)
                    self.send_response(200)
                    self.send_header("Content-Type", "image/jpeg")
                    self.send_header("X-Capture-Ms", f"{ms:.2f}")
                    self.send_header("Content-Length", str(len(jpg)))
                    self.end_headers()
                    self.wfile.write(jpg)
                except Exception as err:
                    self._send_json(500, {"ok": False, "error": str(err)})
                return
            if self.path == "/stream.mjpg":
                self.send_response(200)
                self.send_header("Content-Type", "multipart/x-mixed-replace; boundary=frame")
                self.send_header("Cache-Control", "no-cache")
                self.end_headers()
                try:
                    while True:
                        t0 = time.perf_counter()
                        jpg, _ = ws.capture_jpeg(quality=75)
                        self.wfile.write(
                            b"--frame\r\nContent-Type: image/jpeg\r\nContent-Length: "
                            + str(len(jpg)).encode()
                            + b"\r\n\r\n"
                            + jpg
                            + b"\r\n"
                        )
                        self.wfile.flush()
                        dt = time.perf_counter() - t0
                        time.sleep(max(0.0, 0.05 - dt))  # ~20 FPS
                except (BrokenPipeError, ConnectionResetError, OSError):
                    return
            self._send_json(404, {"error": "not found"})

        def do_POST(self) -> None:
            length = int(self.headers.get("Content-Length") or 0)
            body = json.loads(self.rfile.read(length).decode("utf-8")) if length > 0 else {}
            try:
                if self.path == "/launch":
                    rec = ws.launch(str(body.get("command") or ""), body.get("args"))
                    self._send_json(200, {"ok": True, **rec})
                    return
                if self.path == "/close":
                    res = ws.close(pid=body.get("pid"), close_all=bool(body.get("all")))
                    self._send_json(200, {"ok": True, **res})
                    return
                self._send_json(404, {"error": "not found"})
            except Exception as err:
                self._send_json(400, {"ok": False, "error": str(err)})

    return Handler


def main() -> None:
    parser = argparse.ArgumentParser(description="Ghosthand isolated virtual desktop daemon")
    parser.add_argument("--display", default=DEFAULT_DISPLAY)
    parser.add_argument("--width", type=int, default=DEFAULT_WIDTH)
    parser.add_argument("--height", type=int, default=DEFAULT_HEIGHT)
    parser.add_argument("--host", default=DEFAULT_HOST)
    parser.add_argument("--port", type=int, default=DEFAULT_PORT)
    args = parser.parse_args()

    ws = GhostWorkspace(args.display, args.width, args.height)
    ws.start()
    server = ThreadingHTTPServer((args.host, args.port), make_handler(ws))

    def _shutdown(*_a: Any) -> None:
        threading.Thread(target=server.shutdown, daemon=True).start()

    signal.signal(signal.SIGTERM, _shutdown)
    signal.signal(signal.SIGINT, _shutdown)
    sys.stderr.write(
        f"ghost-workspace ready on DISPLAY={args.display} ({args.width}x{args.height}) "
        f"viewer=http://{args.host}:{args.port}/\n"
    )
    sys.stderr.flush()
    try:
        server.serve_forever()
    finally:
        ws.stop()


if __name__ == "__main__":
    main()
