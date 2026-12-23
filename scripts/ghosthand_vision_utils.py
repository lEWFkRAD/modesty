#!/usr/bin/env python3
"""Pure vision / ROI cropping & model-JPEG encoding helpers for Ghosthand.

Kept free of X11, AT-SPI, and PyTorch imports so ROI math and downscaling can be
imported and unit-tested cleanly in lightweight environments.
"""
from __future__ import annotations

import io
import mmap
import os
import struct
import subprocess
import threading
import time
from pathlib import Path
from typing import Any

import numpy as np
from PIL import Image

MODEL_IMAGE_MAX_SIDE = 1280
JPEG_QUALITY = 80
WAYLAND_SHM_MAGIC = 0x4748574C
WAYLAND_SHM_HEADER_FMT = "<IIIIIIQQ24x"
WAYLAND_SHM_HEADER_SIZE = struct.calcsize(WAYLAND_SHM_HEADER_FMT)
WAYLAND_SHM_PATH = "/dev/shm/ghosthand_wayland_desktop.shm"


def downscale_bgr_for_model(bgr: np.ndarray, max_side: int = MODEL_IMAGE_MAX_SIDE) -> np.ndarray:
    """Cap image long edge to max_side (default 1280px) before sending to an LLM."""
    h, w = bgr.shape[:2]
    long_edge = max(h, w)
    if max_side <= 0 or long_edge <= max_side:
        return bgr
    scale = max_side / float(long_edge)
    nw, nh = max(1, int(round(w * scale))), max(1, int(round(h * scale)))
    try:
        import cv2  # type: ignore

        return cv2.resize(bgr, (nw, nh), interpolation=cv2.INTER_AREA)
    except Exception:
        rgb = bgr[:, :, :3][:, :, ::-1]
        resized = Image.fromarray(rgb).resize((nw, nh), Image.Resampling.BILINEAR)
        return np.asarray(resized, dtype=np.uint8)[:, :, ::-1]


def encode_model_jpeg(
    bgr: np.ndarray,
    *,
    turbojpeg: Any = None,
    max_side: int = MODEL_IMAGE_MAX_SIDE,
    quality: int = JPEG_QUALITY,
) -> bytes | None:
    """Downscale BGR frame for VLM consumption and encode via TurboJPEG (or PIL fallback)."""
    scaled = downscale_bgr_for_model(bgr, max_side=max_side)
    if turbojpeg is not None and getattr(turbojpeg, "available", False):
        return turbojpeg.encode_bgr_array(scaled, quality=quality)
    buf = io.BytesIO()
    rgb = scaled[:, :, :3][:, :, ::-1]
    Image.fromarray(rgb).save(buf, format="JPEG", quality=quality)
    return buf.getvalue()


def compute_delta_roi(
    w: int,
    h: int,
    change_bbox: list[int] | tuple[int, int, int, int] | None,
    *,
    area_thresh: float = 0.28,
    pad: int = 96,
    min_w: int = 320,
    min_h: int = 240,
) -> tuple[int, int, int, int] | None:
    """Compute a padded delta-vision ROI crop (rx0, ry0, rw, rh) when <area_thresh of display changed.

    Returns None when the change covers too much of the display (caller should send full frame).
    """
    if not change_bbox or len(change_bbox) != 4 or w <= 0 or h <= 0:
        return None
    x0 = max(0, min(int(w), int(change_bbox[0])))
    y0 = max(0, min(int(h), int(change_bbox[1])))
    x1 = max(0, min(int(w), int(change_bbox[2])))
    y1 = max(0, min(int(h), int(change_bbox[3])))
    if x1 <= x0 or y1 <= y0:
        return None
    full_area = float(w * h)
    if float((x1 - x0) * (y1 - y0)) / full_area >= area_thresh:
        return None
    rx0 = max(0, x0 - pad)
    ry0 = max(0, y0 - pad)
    rx1 = min(int(w), x1 + pad)
    ry1 = min(int(h), y1 + pad)
    if (rx1 - rx0) < min_w and w >= min_w:
        cx = (rx0 + rx1) // 2
        rx0 = max(0, min(int(w) - min_w, cx - min_w // 2))
        rx1 = rx0 + min_w
    if (ry1 - ry0) < min_h and h >= min_h:
        cy = (ry0 + ry1) // 2
        ry0 = max(0, min(int(h) - min_h, cy - min_h // 2))
        ry1 = ry0 + min_h
    rw = rx1 - rx0
    rh = ry1 - ry0
    if rw <= 0 or rh <= 0 or float(rw * rh) / full_area >= 0.50:
        return None
    return (int(rx0), int(ry0), int(rw), int(rh))


def compute_foveated_roi(
    w: int,
    h: int,
    *,
    focus_x: int | None = None,
    focus_y: int | None = None,
    zoom: bool = False,
) -> tuple[int, int, int, int] | None:
    """Compute a high-resolution foveated crop for super-ultrawide/dual displays or stuck-click zoom recovery.

    - When `zoom=True` and `(focus_x, focus_y)` is given: returns a crisp 960x640 crop centered on the target.
    - When `w / h > 2.2` (e.g. 4096x1152 dual-monitor): returns a 16:9-proportioned viewport (~2048x1152)
      centered horizontally on gaze / cursor / active window so text stays 2x sharper (4x pixels) at 1280px max_side.
    """
    if w <= 0 or h <= 0:
        return None
    if zoom and focus_x is not None and focus_y is not None:
        zw = min(int(w), 960)
        zh = min(int(h), 640)
        rx0 = max(0, min(int(w) - zw, int(focus_x) - zw // 2))
        ry0 = max(0, min(int(h) - zh, int(focus_y) - zh // 2))
        return (rx0, ry0, zw, zh)
    if (float(w) / float(h)) > 2.2:
        vw = min(int(w), max(1280, int(round(h * 1.78))))
        if vw >= int(w * 0.92):
            return None
        fx = int(focus_x) if focus_x is not None else (w // 2)
        rx0 = max(0, min(int(w) - vw, fx - vw // 2))
        return (rx0, 0, vw, int(h))
    return None


def draw_gaze_reticle_bgr(bgr: np.ndarray, gx: int, gy: int) -> np.ndarray:
    """Draw a subtle high-contrast cyan target reticle at `(gx, gy)` on a copy of `bgr`."""
    out = bgr.copy()
    h, w = out.shape[:2]
    if not (0 <= gx < w and 0 <= gy < h):
        return out
    try:
        import cv2  # type: ignore

        cv2.circle(out, (gx, gy), 18, (0, 0, 0), 3, cv2.LINE_AA)
        cv2.circle(out, (gx, gy), 18, (255, 235, 60), 2, cv2.LINE_AA)
        cv2.line(out, (gx - 26, gy), (gx - 10, gy), (255, 235, 60), 2, cv2.LINE_AA)
        cv2.line(out, (gx + 10, gy), (gx + 26, gy), (255, 235, 60), 2, cv2.LINE_AA)
        cv2.line(out, (gx, gy - 26), (gx, gy - 10), (255, 235, 60), 2, cv2.LINE_AA)
        cv2.line(out, (gx, gy + 10), (gx, gy + 26), (255, 235, 60), 2, cv2.LINE_AA)
    except Exception:
        pass
    return out


class WaylandShmDesktopCapture:
    """Lazy, zero-idle-CPU reader for native GNOME Wayland Mutter ScreenCast PipeWire SHM frames."""

    def __init__(
        self,
        env: dict[str, str],
        *,
        shm_path: str = WAYLAND_SHM_PATH,
        helper_script: str | Path | None = None,
        idle_timeout_s: float = 30.0,
    ) -> None:
        self.env = dict(env)
        self.shm_path = shm_path
        self.helper_script = (
            Path(helper_script)
            if helper_script is not None
            else (Path(__file__).resolve().parent / "ghosthand_wayland_capture.py")
        )
        self.idle_timeout_s = float(idle_timeout_s)
        self._lock = threading.Lock()
        self._proc: subprocess.Popen[bytes] | None = None
        self._fd: int | None = None
        self._mm: mmap.mmap | None = None
        self._mm_size: int = 0
        self._last_fail_ts: float = 0.0
        self.last_error: str | None = None
        self.last_native_size: tuple[int, int] = (0, 0)

    @property
    def is_wayland(self) -> bool:
        return bool(
            (self.env.get("WAYLAND_DISPLAY") or "").strip()
            or (self.env.get("XDG_SESSION_TYPE") or "").strip().lower() == "wayland"
        )

    def _close_mmap(self) -> None:
        if self._mm is not None:
            try:
                self._mm.close()
            except Exception:
                pass
            self._mm = None
            self._mm_size = 0
        if self._fd is not None:
            try:
                os.close(self._fd)
            except Exception:
                pass
            self._fd = None

    def _open_mmap(self) -> bool:
        try:
            st = os.stat(self.shm_path)
            if st.st_size < WAYLAND_SHM_HEADER_SIZE:
                return False
            if self._mm is not None and st.st_size == self._mm_size:
                return True
            self._close_mmap()
            fd = os.open(self.shm_path, os.O_RDWR)
            mm = mmap.mmap(fd, st.st_size)
            self._fd = fd
            self._mm = mm
            self._mm_size = st.st_size
            return True
        except OSError:
            return False

    def _ensure_helper_locked(self, target_w: int, target_h: int) -> int:
        if self._proc is not None and self._proc.poll() is None:
            return 0
        if not self.helper_script.is_file():
            self.last_error = f"missing helper {self.helper_script}"
            return -1
        launch_ns = time.monotonic_ns()
        cmd = [
            "/usr/bin/python3",
            str(self.helper_script),
            "--shm",
            self.shm_path,
            "--width",
            str(max(0, int(target_w))),
            "--height",
            str(max(0, int(target_h))),
            "--idle-timeout",
            str(self.idle_timeout_s),
        ]
        self._proc = subprocess.Popen(
            cmd,
            env=self.env,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            start_new_session=True,
        )
        return launch_ns

    def grab_bgr(
        self,
        *,
        target_w: int = 0,
        target_h: int = 0,
        startup_timeout_s: float = 2.5,
    ) -> tuple[np.ndarray, float] | None:
        """Grab latest native Wayland desktop BGR frame (resizing to logical `target_w x target_h` if requested)."""
        if not self.is_wayland:
            return None
        now = time.monotonic()
        if self._last_fail_ts > 0.0 and (now - self._last_fail_ts) < 3.0:
            return None

        t0 = time.perf_counter()
        with self._lock:
            launch_ns = self._ensure_helper_locked(target_w, target_h)
            if launch_ns < 0:
                self._last_fail_ts = time.monotonic()
                return None

            request_ns = 0  # set once the shared memory is open; only a frame captured after it counts
            relaunched = False
            deadline = time.monotonic() + startup_timeout_s
            bgrx_view: np.ndarray | None = None
            w = h = stride = 0
            while time.monotonic() <= deadline:
                if self._proc is not None and self._proc.poll() == 0 and not relaunched:
                    relaunched = True  # it stopped by itself (idle, or no frame) just as we asked
                    launch_ns, request_ns = self._ensure_helper_locked(target_w, target_h), 0
                    if launch_ns > 0:
                        continue
                if self._proc is not None and self._proc.poll() is not None:
                    self.last_error = f"wayland helper exited rc={self._proc.returncode}"
                    self._last_fail_ts = time.monotonic()
                    return None
                if not self._open_mmap() or self._mm is None:
                    time.sleep(0.015)
                    continue
                if not request_ns:
                    if launch_ns > 0:
                        request_ns = launch_ns  # a new helper takes its first frame without being asked
                    else:
                        request_ns = time.monotonic_ns()
                        struct.pack_into("<Q", self._mm, 32, request_ns)
                magic, seq1, fw, fh, fstride, slot, ts_ns, _touch = struct.unpack_from(
                    WAYLAND_SHM_HEADER_FMT, self._mm, 0
                )
                if (
                    magic != WAYLAND_SHM_MAGIC
                    or seq1 == 0
                    or (seq1 & 1) != 0
                    or fw == 0
                    or fh == 0
                    or ts_ns < request_ns
                ):
                    time.sleep(0.003)
                    continue
                slot_bytes = (self._mm_size - WAYLAND_SHM_HEADER_SIZE) // 2
                needed = fstride * fh
                if needed <= 0 or needed > slot_bytes or slot not in (0, 1):
                    time.sleep(0.015)
                    continue
                offset = WAYLAND_SHM_HEADER_SIZE + slot * slot_bytes
                raw = self._mm[offset : offset + needed]
                magic2, seq2 = struct.unpack_from("<II", self._mm, 0)
                if magic2 == WAYLAND_SHM_MAGIC and seq2 == seq1:
                    w, h, stride = int(fw), int(fh), int(fstride)
                    self.last_native_size = (w, h)
                    bgrx_view = np.frombuffer(raw, dtype=np.uint8).reshape((h, stride))
                    break
                time.sleep(0.005)

            if bgrx_view is None:
                self.last_error = "timed out waiting for Wayland PipeWire frame"
                self._last_fail_ts = time.monotonic()
                return None

            bgr = np.ascontiguousarray(bgrx_view[:, : w * 4].reshape((h, w, 4))[:, :, :3])
            self.last_error = None

        if target_w > 0 and target_h > 0 and (w != target_w or h != target_h):
            try:
                import cv2  # type: ignore

                bgr = cv2.resize(bgr, (int(target_w), int(target_h)), interpolation=cv2.INTER_LINEAR)
            except Exception:
                rgb = bgr[:, :, ::-1]
                resized = Image.fromarray(rgb).resize((int(target_w), int(target_h)), Image.Resampling.BILINEAR)
                bgr = np.asarray(resized, dtype=np.uint8)[:, :, ::-1]

        return bgr, (time.perf_counter() - t0) * 1000.0

    def close(self) -> None:
        with self._lock:
            self._close_mmap()
            if self._proc is not None and self._proc.poll() is None:
                try:
                    self._proc.terminate()
                    self._proc.wait(timeout=2.0)
                except Exception:
                    try:
                        self._proc.kill()
                    except Exception:
                        pass
            self._proc = None
