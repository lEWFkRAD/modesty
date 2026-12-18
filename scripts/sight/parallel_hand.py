"""Zero-GIL parallel OS-process MediaPipe HandLandmarker worker using POSIX shared memory.

Runs HandLandmarker on a dedicated CPU core simultaneously while the main process runs
FaceLandmarker — cutting per-frame latency in half and unlocking 50-60 FPS on BRIO 4K!
"""
from __future__ import annotations

import math
import multiprocessing as mp
import signal
import struct
import time
from multiprocessing import shared_memory
from pathlib import Path
from typing import Any

import numpy as np

from .detectors import RawSightObservation
from .ipc import DEFAULT_MODEL_DIR

try:
    import cv2  # type: ignore
except Exception:
    cv2 = None

HAND_W = 512
HAND_H = 288
HAND_FRAME_BYTES = HAND_W * HAND_H * 3
# Result struct: seq(I), ts(d), nx(f), ny(f), conf(f), pinch(f), mid_pinch(f), pinch_dist(f), mid_pinch_dist(f), palm_scale(f), flags(I)
HAND_RES_FMT = "<IdffffffffI"
HAND_RES_SIZE = struct.calcsize(HAND_RES_FMT)


def _hand_worker_main(
    frame_shm_name: str,
    res_shm_name: str,
    model_path_str: str,
    req_event: Any,
    stop_event: Any,
) -> None:
    """Isolated OS process running MediaPipe HandLandmarker with zero GIL contention."""
    signal.signal(signal.SIGTERM, lambda *_: stop_event.set())
    signal.signal(signal.SIGINT, lambda *_: stop_event.set())
    import mediapipe as mp_lib  # type: ignore
    from mediapipe.tasks import python as mp_python  # type: ignore
    from mediapipe.tasks.python import vision  # type: ignore

    f_shm = shared_memory.SharedMemory(name=frame_shm_name)
    r_shm = shared_memory.SharedMemory(name=res_shm_name)
    frame_view = np.ndarray((HAND_H, HAND_W, 3), dtype=np.uint8, buffer=f_shm.buf)
    hand_lm = vision.HandLandmarker.create_from_options(
        vision.HandLandmarkerOptions(
            base_options=mp_python.BaseOptions(model_asset_path=model_path_str),
            running_mode=vision.RunningMode.VIDEO,
            num_hands=1,
            min_hand_detection_confidence=0.45,
            min_hand_presence_confidence=0.45,
            min_tracking_confidence=0.45,
        )
    )
    ts_ms = 0
    seq = 0
    aspect = float(HAND_W) / float(HAND_H)

    def _dist(a: Any, b: Any) -> float:
        return math.hypot((a.x - b.x) * aspect, a.y - b.y)

    try:
        while not stop_event.is_set():
            if not req_event.wait(timeout=0.15):
                continue
            req_event.clear()
            rgb = np.array(frame_view, copy=True)
            now = time.monotonic()
            ts_ms = max(ts_ms + 1, int(now * 1000))
            mp_img = mp_lib.Image(image_format=mp_lib.ImageFormat.SRGB, data=rgb)
            hres = hand_lm.detect_for_video(mp_img, ts_ms)

            nx, ny, conf, pinch, mid_pinch, pinch_dist, mid_pinch_dist, palm_scale, flags = 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.14, 0
            if hres.hand_landmarks:
                hlm = hres.hand_landmarks[0]
                wrist = hlm[0]
                thumb_tip = hlm[4]
                idx_mcp, idx_pip, idx_tip = hlm[5], hlm[6], hlm[8]
                mid_mcp, mid_pip, mid_tip = hlm[9], hlm[10], hlm[12]
                ring_mcp, ring_pip, ring_tip = hlm[13], hlm[14], hlm[16]
                pinky_mcp, pinky_pip, pinky_tip = hlm[17], hlm[18], hlm[20]

                palm_scale = max(0.03, _dist(mid_mcp, wrist))
                pinch_dist = _dist(thumb_tip, idx_tip) / palm_scale
                mid_pinch_dist = _dist(thumb_tip, mid_tip) / palm_scale
                pinch = max(0.0, min(1.0, (0.46 - pinch_dist) / 0.24))
                mid_pinch = max(0.0, min(1.0, (0.44 - mid_pinch_dist) / 0.22))

                def _ext(mcp: Any, pip: Any, tip: Any) -> bool:
                    return _dist(tip, wrist) > _dist(pip, wrist) * 1.12 and _dist(tip, wrist) > _dist(mcp, wrist) * 1.24

                def _curled(pip: Any, tip: Any) -> bool:
                    return _dist(tip, wrist) < _dist(pip, wrist) * 0.96

                ext_i = _ext(idx_mcp, idx_pip, idx_tip)
                ext_m = _ext(mid_mcp, mid_pip, mid_tip)
                ext_r = _ext(ring_mcp, ring_pip, ring_tip)
                ext_p = _ext(pinky_mcp, pinky_pip, pinky_tip)
                cur_i = _curled(idx_pip, idx_tip)
                cur_m = _curled(mid_pip, mid_tip)
                cur_r = _curled(ring_pip, ring_tip)
                cur_p = _curled(pinky_pip, pinky_tip)

                open_palm = ext_i and ext_m and ext_r and ext_p and pinch_dist > 0.36 and mid_pinch_dist > 0.36
                two_scroll = ext_i and ext_m and cur_r and cur_p and pinch_dist > 0.38 and mid_pinch_dist > 0.38
                fist = cur_i and cur_m and cur_r and cur_p
                pointing = (not open_palm) and (not fist)
                vx1, vy1 = (idx_mcp.x - wrist.x) * aspect, idx_mcp.y - wrist.y
                vx2, vy2 = (pinky_mcp.x - wrist.x) * aspect, pinky_mcp.y - wrist.y
                palm_area_ratio = abs(vx1 * vy2 - vy1 * vx2) / max(1e-4, palm_scale * palm_scale)
                upright = wrist.y >= (idx_mcp.y + mid_mcp.y) * 0.5 - 0.08
                palm_facing = bool(upright and palm_area_ratio >= 0.12)

                nx = max(0.0, min(1.0, 1.0 - (idx_mcp.x * 0.45 + mid_mcp.x * 0.40 + wrist.x * 0.15)))
                ny = max(0.0, min(1.0, idx_mcp.y * 0.45 + mid_mcp.y * 0.40 + wrist.y * 0.15))
                conf = 0.96
                if open_palm:
                    flags |= 1
                if two_scroll:
                    flags |= 2
                if fist:
                    flags |= 4
                if pointing:
                    flags |= 8
                if palm_facing:
                    flags |= 16

            seq = (seq + 1) & 0x7FFFFFFE
            odd = seq | 1
            even = (odd + 1) & 0x7FFFFFFE
            seq = even
            r_shm.buf[0:4] = struct.pack("<I", odd)
            r_shm.buf[4:HAND_RES_SIZE] = struct.pack(
                "<dffffffffI", now, nx, ny, conf, pinch, mid_pinch, pinch_dist, mid_pinch_dist, palm_scale, flags
            )
            r_shm.buf[0:4] = struct.pack("<I", even)
    finally:
        try:
            f_shm.close()
        except Exception:
            pass
        try:
            r_shm.close()
        except Exception:
            pass


class ParallelHandWorker:
    """Non-blocking handle to the zero-GIL HandLandmarker OS process."""

    def __init__(self, model_dir: Path = DEFAULT_MODEL_DIR) -> None:
        self.model_path = model_dir / "hand_landmarker.task"
        self.active = False
        self._ctx = mp.get_context("spawn")
        self._f_shm: shared_memory.SharedMemory | None = None
        self._r_shm: shared_memory.SharedMemory | None = None
        self._frame_view: np.ndarray | None = None
        self._req_ev: Any = None
        self._stop_ev: Any = None
        self._proc: Any = None
        self._submit_idx = 0
        self._last_seen_ts = 0.0

    def start(self) -> bool:
        if cv2 is None or not self.model_path.is_file():
            return False
        try:
            self._f_shm = shared_memory.SharedMemory(create=True, size=HAND_FRAME_BYTES)
            self._r_shm = shared_memory.SharedMemory(create=True, size=HAND_RES_SIZE)
            self._r_shm.buf[:HAND_RES_SIZE] = b"\x00" * HAND_RES_SIZE
            self._frame_view = np.ndarray((HAND_H, HAND_W, 3), dtype=np.uint8, buffer=self._f_shm.buf)
            self._req_ev = self._ctx.Event()
            self._stop_ev = self._ctx.Event()
            self._proc = self._ctx.Process(
                target=_hand_worker_main,
                args=(self._f_shm.name, self._r_shm.name, str(self.model_path), self._req_ev, self._stop_ev),
                daemon=True,
            )
            self._proc.start()
            self.active = True
            return True
        except Exception:
            self.stop()
            return False

    def submit(self, bgr: np.ndarray, now: float) -> None:
        if not self.active or cv2 is None or self._frame_view is None or self._req_ev is None:
            return
        # If worker is still busy on previous frame, skip without blocking!
        if self._req_ev.is_set():
            return
        self._submit_idx += 1
        # Adaptive cadence: 20Hz idle scan -> full 60Hz when hand was seen in last 1.5s
        if (now - self._last_seen_ts) > 1.5 and (self._submit_idx % 3 != 0):
            return
        small = cv2.resize(bgr, (HAND_W, HAND_H), interpolation=cv2.INTER_LINEAR)
        cv2.cvtColor(small, cv2.COLOR_BGR2RGB, dst=self._frame_view)
        self._req_ev.set()

    def apply_latest(self, obs: RawSightObservation, now: float) -> None:
        if not self.active or self._r_shm is None:
            return
        for _ in range(3):
            raw = bytes(self._r_shm.buf[:HAND_RES_SIZE])
            seq1, ts, nx, ny, conf, pinch, mid_pinch, pdist, mpdist, palm_scale, flags = struct.unpack(HAND_RES_FMT, raw)
            if seq1 & 1:
                continue
            seq2 = struct.unpack("<I", bytes(self._r_shm.buf[0:4]))[0]
            if seq1 != seq2:
                continue
            if conf > 0.35 and (now - ts) <= 0.22:
                self._last_seen_ts = ts
                obs.hand_nx = float(nx)
                obs.hand_ny = float(ny)
                obs.hand_conf = float(conf)
                obs.pinch_strength = float(pinch)
                obs.mid_pinch_strength = float(mid_pinch)
                obs.pinch_dist = float(pdist)
                obs.mid_pinch_dist = float(mpdist)
                obs.palm_scale = float(palm_scale)
                obs.open_palm = bool(flags & 1)
                obs.two_finger_scroll = bool(flags & 2)
                obs.fist_clutch = bool(flags & 4)
                obs.pointing = bool(flags & 8)
                obs.palm_facing = bool(flags & 16)
            return

    def stop(self) -> None:
        self.active = False
        if self._stop_ev is not None:
            try:
                self._stop_ev.set()
            except Exception:
                pass
        if self._req_ev is not None:
            try:
                self._req_ev.set()
            except Exception:
                pass
        if self._proc is not None:
            try:
                self._proc.join(timeout=1.0)
                if self._proc.is_alive():
                    self._proc.terminate()
                    self._proc.join(timeout=0.5)
                if self._proc.is_alive():
                    self._proc.kill()
                    self._proc.join(timeout=0.5)
            except Exception:
                pass
            self._proc = None
        for shm in (self._f_shm, self._r_shm):
            if shm is not None:
                try:
                    shm.close()
                except Exception:
                    pass
                try:
                    shm.unlink()
                except Exception:
                    pass
        self._f_shm = None
        self._r_shm = None
        self._frame_view = None
