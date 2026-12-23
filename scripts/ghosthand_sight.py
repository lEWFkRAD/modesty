#!/usr/bin/env python3
"""Ghosthand Sight Daemon (`ghosthand_sight.py`) — modular entrypoint & HTTP API (:8769).

Core components live in `scripts/sight/`:
  - `sight/filters.py`      : One-Euro filters + head-tilt-proof Ridge/RBF GazeCalibrator
  - `sight/detectors.py`    : MediaPipe Tasks Face+Iris+Hand detector & OpenCV fallback
  - `sight/fusion.py`       : Pre-blink rollback, keyboard-glance gate, gaze+hand fusion
  - `sight/hand_control.py` : Gaze-Bounded 1:1 Hand Fine-Tuner & gesture state machine
  - `sight/uinput_io.py`    : Pure EV_ABS pointer, pure EV_REL mouse/scroll, keyboard, watchers
  - `sight/ipc.py`          : Lock-free `/dev/shm` seqlock publisher, HTTP pusher, display env
"""
from __future__ import annotations

import argparse
import collections
import http.client
import http.server
import json
import math
import os
import re
import signal
import socketserver
import subprocess
import sys
import threading
import time
import urllib.parse
from pathlib import Path
from typing import Any

import numpy as np

_SCRIPTS_DIR = Path(__file__).resolve().parent
if str(_SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(_SCRIPTS_DIR))

from ghosthand_common import (  # noqa: E402
    ghosthand_auth_headers,
    http_post_json,
    load_ghosthand_token as load_ghosthand_auth_token,
)

from sight.filters import eye_contact_zone  # noqa: E402
from sight import (  # noqa: E402
    BrioIrGazeTracker,
    DEFAULT_AUX_CALIBRATION_PATH,
    DEFAULT_CALIBRATION_PATH,
    DEFAULT_CAMERA,
    DEFAULT_GHOSTHAND_URL,
    DEFAULT_MODEL_DIR,
    DEFAULT_PORT,
    DEFAULT_SIGHT_PREFS_PATH,
    DesktopCursorReader,
    GazeCalibrator,
    GnomeFocusController,
    HandCalibrator,
    HandTrackpadController,
    HologramBoundsReader,
    MediaPipeTasksSightDetector,
    OneEuroFilter1D,
    OneEuroFilter2D,
    OpenCvSightDetector,
    ParallelHandWorker,
    PhysicalKeyboardWatcher,
    PhysicalMouseWatcher,
    PointerPusher,
    RawSightObservation,
    SHM_POINTER_FMT,
    SHM_POINTER_PATH,
    SHM_POINTER_SIZE,
    ShmPointerPublisher,
    SightFusionEngine,
    SightState,
    UinputAbsolutePointer,
    UinputKeyboard,
    UinputRelativeMouse,
    detect_screen_geometry,
    resolve_graphical_env,
    unlock_v4l2_fps,
)

try:
    import cv2  # type: ignore
except Exception:
    cv2 = None

OVERLAY_SCRIPT = _SCRIPTS_DIR / "ghosthand_overlay.py"
_PointerPusher = PointerPusher


CAL_SAMPLE_S = 0.8


class AuthenticatedPointerPusher(PointerPusher):
    """PointerPusher that attaches Ghosthand's bearer token to every push (alias kept for compatibility)."""

    pass


class SightDaemon:
    """Camera capture loop, Sight fusion, Hand Fine-Tuner, overlay manager, and uinput bridge."""

    def __init__(
        self,
        *,
        camera: int = DEFAULT_CAMERA,
        hand_camera: int | None = None,
        stereo_cameras: list[int] | None = None,
        ghosthand_url: str = DEFAULT_GHOSTHAND_URL,
        workspace: str = "desktop",
        mode: str = "eyes_pinch",
        fps: int = 30,
        gesture_click: bool = False,
        control_cursor: bool = False,
        auto_focus: bool = False,
        hand_control: bool | None = None,
        gaze_jump: bool = True,
        ir_camera: int | None = None,
        auth_token: str | None = None,
        prefs_path: Path = DEFAULT_SIGHT_PREFS_PATH,
    ) -> None:
        self.prefs_path = prefs_path
        saved_prefs = self._load_prefs()
        eff_hand_control = (
            bool(hand_control)
            if hand_control is not None
            else bool(saved_prefs.get("hand_control", True))
        )
        eff_gaze_jump = bool(saved_prefs.get("gaze_jump", gaze_jump))
        eff_engage_mode = str(saved_prefs.get("engage_mode") or "intent")
        eff_sensitivity = float(saved_prefs.get("hand_sensitivity", 1.0))
        eff_pinch_thresh = float(saved_prefs.get("pinch_threshold", 0.68))
        eff_magnetic_snap = bool(saved_prefs.get("magnetic_snap", True))
        eff_mode = str(saved_prefs.get("mode") or mode)
        if eff_mode not in ("eyes_pinch", "hand_ray", "fused"):
            eff_mode = mode
        self.online_drift: bool = bool(saved_prefs.get("online_drift", False))

        self.camera = camera
        self.hand_camera = hand_camera
        self.stereo_cameras = [int(c) for c in (stereo_cameras or [])]
        # Opt-in dedicated IR camera (--ir-camera N); Logitech BRIO hardware-multiplexes
        # its onboard RGB (/dev/video2) and IR (/dev/video4) on one UVC ISP so don't auto-open both.
        self.ir_camera = ir_camera
        self.ghosthand_url = ghosthand_url
        self.ghosthand_auth_token = auth_token if auth_token is not None else load_ghosthand_auth_token()
        self.workspace = workspace
        self.fps = max(5, min(int(fps), 90))
        self.gesture_click = bool(saved_prefs.get("gesture_click", gesture_click))
        self.control_cursor = bool(saved_prefs.get("control_cursor", control_cursor))
        self.auto_focus = bool(saved_prefs.get("auto_focus", auto_focus))
        self.screen_w, self.screen_h = detect_screen_geometry()
        self.screen_aspect = self.screen_w / float(max(1, self.screen_h))

        self.calibrator = GazeCalibrator(path=DEFAULT_CALIBRATION_PATH)
        self.aux_calibrator = GazeCalibrator(path=DEFAULT_AUX_CALIBRATION_PATH)
        self.hand_calibrator = HandCalibrator()
        self.fusion = SightFusionEngine(
            mode=eff_mode,
            calibrator=self.calibrator,
            aux_calibrator=self.aux_calibrator,
            screen_aspect=self.screen_aspect,
        )
        self.pusher = AuthenticatedPointerPusher(ghosthand_url, auth_token=self.ghosthand_auth_token)
        self.shm = ShmPointerPublisher()
        self.hologram_reader = HologramBoundsReader()
        self.hologram_rect: tuple[float, float, float, float] | None = None
        self.looking_at_hologram: bool = False
        self.eye_contact_ready = False
        # On Wayland the X11 position freezes over native windows. Learning from it would spoil the calibration.
        self.pointer_unknown = bool(os.environ.get("WAYLAND_DISPLAY"))
        self._in_holo_hit_raw: bool = False
        self._hologram_dwell_start: float = 0.0
        self._hologram_look_until: float = 0.0
        self._last_hologram_look_ts: float = 0.0
        self._last_work_target: dict[str, Any] | None = None
        self.uinput = UinputAbsolutePointer()
        self.rel_mouse = UinputRelativeMouse()
        self.hand_ctl = HandTrackpadController(
            self.uinput,
            self.rel_mouse,
            calibrator=self.hand_calibrator,
            screen_w=self.screen_w,
            screen_h=self.screen_h,
            enabled=eff_hand_control,
            gaze_jump=eff_gaze_jump,
            sensitivity=eff_sensitivity,
            pinch_threshold=eff_pinch_thresh,
            magnetic_snap=eff_magnetic_snap,
            engage_mode=eff_engage_mode,
        )
        self.keyboard = UinputKeyboard()
        self.mouse_watcher = PhysicalMouseWatcher()
        self.kbd_watcher = PhysicalKeyboardWatcher()
        self.cursor_reader = DesktopCursorReader(self.screen_w, self.screen_h)
        self._last_xptr_xy: tuple[float, float] | None = None
        self._last_xptr_down: bool = False
        self._last_xptr_move_ts: float = 0.0
        self._last_xptr_poll_ts: float = 0.0
        self._last_esc_down: bool = False
        self._last_esc_press_ts: float = 0.0
        self._last_esc_fire_ts: float = 0.0
        self._last_esc_poll_ts: float = 0.0
        self.double_esc_count: int = 0
        self.focus_ctl = GnomeFocusController()

        self._dictate_lock = threading.Lock()
        self._last_dictate_xy: tuple[float, float] | None = None
        self._last_dictate_ts: float = 0.0
        self._last_dictate_len: int = 0
        self._voice_state: str = "idle"
        self._voice_state_ts: float = 0.0
        self._latched_xy: tuple[float, float] | None = None
        self._latched_ts: float = 0.0
        self._last_focused_xy: tuple[float, float] | None = None

        self._push_lock = threading.Lock()
        self._push_pending: dict[str, Any] | None = None
        self._push_event = threading.Event()
        self._preview_requested_ts: float = 0.0
        self._fps_ts_deque: collections.deque[float] = collections.deque(maxlen=90)
        self.live_fps: float = 0.0

        # Avoid loading a duplicate HandLandmarker graph in the main process when the parallel
        # worker can run hands on its own core; falls back to in-process hands if worker fails.
        has_hand_model = (DEFAULT_MODEL_DIR / "hand_landmarker.task").is_file() and cv2 is not None
        mp_det = MediaPipeTasksSightDetector(run_hands=(not has_hand_model))
        self.detector: Any = mp_det if mp_det.available else OpenCvSightDetector()
        self.hand_worker: ParallelHandWorker | None = ParallelHandWorker() if (mp_det.available and has_hand_model) else None
        self.ir_tracker: BrioIrGazeTracker | None = (
            BrioIrGazeTracker(device_index=self.ir_camera) if self.ir_camera is not None else None
        )
        self.ir_glint_locked: bool = False
        self.v4l2_fps_unlocked: bool = False
        self.aux_detector: Any = None
        self._aux_obs_lock = threading.Lock()
        self._aux_obs: RawSightObservation | None = None
        self._aux_frame: np.ndarray | None = None
        if self.hand_camera is not None or len(self.stereo_cameras) >= 2:
            aux_mp = MediaPipeTasksSightDetector(run_hands=(self.hand_camera is not None))
            self.aux_detector = aux_mp if aux_mp.available else OpenCvSightDetector()
        self.backend_name = "mediapipe-tasks" if mp_det.available else "opencv-fallback"

        self._stop = threading.Event()
        self._thread: threading.Thread | None = None
        self._aux_thread: threading.Thread | None = None
        self._push_thread: threading.Thread | None = None
        self._overlay_lock = threading.Lock()
        self._hud_proc: subprocess.Popen[bytes] | None = None
        self._pill_proc: subprocess.Popen[bytes] | None = None
        self._cal_proc: subprocess.Popen[bytes] | None = None
        self._preview_lock = threading.Lock()
        self._last_preview_jpg: bytes | None = None
        self._last_raw_jpg: bytes | None = None
        self._raw_requested_ts: float = 0.0

        self.frames_processed = 0
        self.last_push_ok = False
        self.camera_open = False
        self.camera_res: list[int] | None = None
        self.aux_camera_open = False
        self.aux_camera_res: list[int] | None = None
        self.camera_error: str | None = None

    def _load_prefs(self) -> dict[str, Any]:
        try:
            if self.prefs_path.is_file():
                d = json.loads(self.prefs_path.read_text(encoding="utf-8"))
                return d if isinstance(d, dict) else {}
        except Exception:
            pass
        return {}

    def save_prefs(self) -> None:
        try:
            self.prefs_path.parent.mkdir(parents=True, exist_ok=True)
            data = {
                "version": 1,
                "mode": self.fusion.mode,
                "hand_control": self.hand_ctl.enabled,
                "gaze_jump": self.hand_ctl.gaze_jump,
                "hand_sensitivity": round(self.hand_ctl.sensitivity, 3),
                "pinch_threshold": round(self.hand_ctl.pinch_threshold, 3),
                "magnetic_snap": self.hand_ctl.magnetic_snap,
                "engage_mode": self.hand_ctl.engage_mode,
                "gesture_click": self.gesture_click,
                "control_cursor": self.control_cursor,
                "auto_focus": self.auto_focus,
                "online_drift": self.online_drift,
            }
            tmp = self.prefs_path.with_suffix(".tmp")
            tmp.write_text(json.dumps(data, indent=2), encoding="utf-8")
            tmp.replace(self.prefs_path)
        except Exception:
            pass

    def start(self) -> None:
        self.mouse_watcher.start()
        self.kbd_watcher.start()
        if self.auto_focus:
            self.focus_ctl.set_enabled(True)
        if self.hand_worker is not None and self.hand_worker.start():
            if hasattr(self.detector, "run_hands"):
                self.detector.run_hands = False
        elif isinstance(self.detector, MediaPipeTasksSightDetector) and not self.detector.run_hands:
            # Fallback to in-process hands if ParallelHandWorker could not start
            fb = MediaPipeTasksSightDetector(run_hands=True)
            if fb.available:
                self.detector = fb
        if self.ir_tracker is not None:
            self.ir_tracker.start()
        if self.hand_ctl.enabled:
            self.set_pill_overlay(True)
        self._push_thread = threading.Thread(target=self._push_loop, daemon=True)
        self._push_thread.start()
        self._thread = threading.Thread(target=self._run_loop, daemon=True)
        self._thread.start()
        aux_idx = self.hand_camera if self.hand_camera is not None else (
            self.stereo_cameras[1] if len(self.stereo_cameras) >= 2 else None
        )
        if aux_idx is not None and self.aux_detector is not None:
            self._aux_thread = threading.Thread(target=self._run_aux_loop, args=(aux_idx,), daemon=True)
            self._aux_thread.start()

    def stop(self) -> None:
        self._stop.set()
        self._push_event.set()
        if self.hand_worker is not None:
            self.hand_worker.stop()
        if self.ir_tracker is not None:
            self.ir_tracker.stop()
        self.mouse_watcher.stop()
        self.kbd_watcher.stop()
        self.cursor_reader.close()
        self.focus_ctl.set_enabled(False)
        self.set_hud_overlay(False)
        self.set_pill_overlay(False)
        self._stop_proc(self._cal_proc)
        self.hologram_reader.close()
        self.shm.close()
        self.rel_mouse.close()
        self.uinput.close()
        self.keyboard.close()
        for t in (self._thread, self._aux_thread, self._push_thread):
            if t is not None:
                t.join(timeout=0.8)

    def _check_double_esc(self, now_m: float) -> None:
        """25 Hz zero-permission XQueryKeymap double-Esc kill-switch (fires takeover/cancel across the stack)."""
        if (now_m - self._last_esc_poll_ts) < 0.04:
            return
        self._last_esc_poll_ts = now_m
        esc_down = self.cursor_reader.query_escape_down()
        if esc_down and not self._last_esc_down:
            if self._last_esc_press_ts > 0.0 and (now_m - self._last_esc_press_ts) <= 0.55:
                if (now_m - self._last_esc_fire_ts) >= 1.0:
                    self._last_esc_fire_ts = now_m
                    self._last_esc_press_ts = 0.0
                    self.double_esc_count += 1
                    threading.Thread(target=self._fire_double_esc_takeover, daemon=True, name="double-esc").start()
            else:
                self._last_esc_press_ts = now_m
        self._last_esc_down = esc_down

    def _fire_double_esc_takeover(self) -> None:
        """Broadcast instant human takeover to Ghosthand daemon (:8767), Reflex loop (:8771), and Voice (:8768)."""
        targets = [
            (f"{self.ghosthand_url.rstrip('/')}/takeover", {"reason": "double_escape"}),
            ("http://127.0.0.1:8771/cancel", {}),
            ("http://127.0.0.1:8768/cancel_action", {"reason": "double_escape"}),
        ]
        for url, body in targets:
            http_post_json(url, body, timeout=0.6)

    def _push_loop(self) -> None:
        while not self._stop.is_set():
            self._push_event.wait(timeout=0.1)
            self._push_event.clear()
            with self._push_lock:
                payload = self._push_pending
                self._push_pending = None
            if payload is not None:
                self.last_push_ok = self.pusher.push(payload)

    def set_auto_focus(self, enabled: bool) -> bool:
        self.auto_focus = bool(enabled)
        self.focus_ctl.set_enabled(self.auto_focus)
        return self.auto_focus

    def set_voice_state(self, state: str, *, latch: bool = False) -> dict[str, Any]:
        st_name = str(state or "idle").strip().lower()
        if st_name not in ("idle", "listening", "wake", "dictated"):
            st_name = "idle"
        now = time.monotonic()
        self._voice_state = st_name
        self._voice_state_ts = now
        if latch or st_name in ("listening", "wake"):
            cur = self.fusion.state
            if cur.confidence >= 0.25 and (now - cur.ts) <= 1.5:
                self._latched_xy = (float(cur.nx), float(cur.ny))
                self._latched_ts = now
        self.shm.publish(
            self.fusion.state,
            voice_state=self._voice_state,
            auto_focus=self.auto_focus,
            hand_state=self.hand_ctl.state,
            snap_locked=self.hand_ctl.snap_locked,
            looking_at_hologram=self.looking_at_hologram,
        )
        recently_looked_holo = (
            self.hologram_rect is not None
            and (self.looking_at_hologram or (self._last_hologram_look_ts > 0.0 and (now - self._last_hologram_look_ts) <= 1.5))
        )
        return {
            "ok": True,
            "voice_state": self._voice_state,
            "addressed_modesty": bool(recently_looked_holo),
            "hologram_active": self.hologram_rect is not None,
            "hologram_look_age_ms": round((now - self._last_hologram_look_ts) * 1000.0, 1) if self._last_hologram_look_ts > 0.0 else None,
            "last_work_target": dict(self._last_work_target) if self._last_work_target else None,
            "latched": [round(self._latched_xy[0], 4), round(self._latched_xy[1], 4)] if self._latched_xy else None,
        }

    def get_target_xy(self, nx: float | None = None, ny: float | None = None) -> tuple[float, float, bool]:
        now = time.monotonic()
        if nx is not None and ny is not None:
            return float(nx), float(ny), True
        if self._latched_xy is not None and (now - self._latched_ts) <= 6.0:
            return self._latched_xy[0], self._latched_xy[1], True
        st = self.fusion.state
        fresh = st.confidence >= 0.25 and (now - st.ts) <= 1.8
        return float(st.nx), float(st.ny), fresh

    @staticmethod
    def _stop_proc(proc: subprocess.Popen[bytes] | None) -> None:
        if proc is not None and proc.poll() is None:
            try:
                proc.terminate()
                proc.wait(timeout=1.5)
            except Exception:
                try:
                    proc.kill()
                except Exception:
                    pass

    def pill_running(self) -> bool:
        with self._overlay_lock:
            return self._pill_proc is not None and self._pill_proc.poll() is None

    def set_pill_overlay(self, enabled: bool) -> dict[str, Any]:
        with self._overlay_lock:
            if not enabled:
                self._stop_proc(self._pill_proc)
                self._pill_proc = None
                return {"ok": True, "pill": False}
            if self._pill_proc is not None and self._pill_proc.poll() is None:
                return {"ok": True, "pill": True, "pid": self._pill_proc.pid}
            env = resolve_graphical_env()
            env["GDK_BACKEND"] = "x11"
            self._pill_proc = subprocess.Popen(
                ["/usr/bin/python3", str(OVERLAY_SCRIPT), "--mode", "pill"],
                env=env,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            return {"ok": True, "pill": True, "pid": self._pill_proc.pid}

    def hud_running(self) -> bool:
        with self._overlay_lock:
            return self._hud_proc is not None and self._hud_proc.poll() is None

    def set_hud_overlay(self, enabled: bool) -> dict[str, Any]:
        with self._overlay_lock:
            if not enabled:
                self._stop_proc(self._hud_proc)
                self._hud_proc = None
                return {"ok": True, "hud": False}
            if self._hud_proc is not None and self._hud_proc.poll() is None:
                return {"ok": True, "hud": True, "pid": self._hud_proc.pid}
            env = resolve_graphical_env()
            env["GDK_BACKEND"] = "x11"
            self._hud_proc = subprocess.Popen(
                ["/usr/bin/python3", str(OVERLAY_SCRIPT), "--mode", "hud"],
                env=env,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            return {"ok": True, "hud": True, "pid": self._hud_proc.pid}

    def launch_fullscreen_calibration(self, recenter_only: bool = False) -> dict[str, Any]:
        with self._overlay_lock:
            self._stop_proc(self._hud_proc)
            self._hud_proc = None
            self._stop_proc(self._cal_proc)
            env = resolve_graphical_env()
            mode = "recenter" if recenter_only else "calibrate"
            self._cal_proc = subprocess.Popen(
                ["/usr/bin/python3", str(OVERLAY_SCRIPT), "--mode", mode],
                env=env,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            return {"ok": True, "pid": self._cal_proc.pid, "mode": mode, "screen": [self.screen_w, self.screen_h]}

    def launch_hand_calibration(self) -> dict[str, Any]:
        with self._overlay_lock:
            self._stop_proc(self._hud_proc)
            self._hud_proc = None
            self._stop_proc(self._cal_proc)
            env = resolve_graphical_env()
            self._cal_proc = subprocess.Popen(
                ["/usr/bin/python3", str(OVERLAY_SCRIPT), "--mode", "hand_calibrate"],
                env=env,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            return {"ok": True, "pid": self._cal_proc.pid, "mode": "hand_calibrate", "screen": [self.screen_w, self.screen_h]}

    def dictate_at_gaze(
        self,
        text: str,
        *,
        click_to_focus: bool = True,
        auto_enter: bool = False,
        nx: float | None = None,
        ny: float | None = None,
    ) -> dict[str, Any]:
        raw = str(text or "").strip()
        if not raw:
            return {"ok": False, "error": "empty text"}
        low = raw.lower().strip(" .,!?")
        with self._dictate_lock:
            if low in ("scratch that", "undo that", "delete that") and self._last_dictate_len > 0:
                self.keyboard.press_key("backspace", count=self._last_dictate_len)
                erased = self._last_dictate_len
                self._last_dictate_len = 0
                return {"ok": True, "action": "scratch", "erased": erased}
            if low in ("press enter", "hit enter", "enter", "send", "run it", "submit"):
                self.keyboard.press_key("enter")
                self._last_dictate_len = 0
                return {"ok": True, "action": "enter", "pressed_enter": True}

            pressed_enter = bool(auto_enter)
            cleaned = raw
            m = re.search(r"(?:[\s,]+)(press enter|hit enter|run it|send it|send)[.!?]*$", cleaned, re.IGNORECASE)
            if m:
                cleaned = cleaned[: m.start()].rstrip(" ,")
                pressed_enter = True
            cleaned = re.sub(r"\bnew line\b", "\n", cleaned, flags=re.IGNORECASE)

            gx, gy, has_fresh_gaze = self.get_target_xy(nx, ny)
            now = time.monotonic()
            if click_to_focus and not has_fresh_gaze and nx is None:
                return {"ok": False, "muted_away": True, "error": "looking away from screen — dictation paused"}

            focused_click = False
            if click_to_focus and has_fresh_gaze:
                need_click = (
                    self._last_dictate_xy is None
                    or (now - self._last_dictate_ts) > 12.0
                    or math.hypot(gx - self._last_dictate_xy[0], gy - self._last_dictate_xy[1]) > 0.075
                )
                if need_click:
                    self.uinput.move(gx, gy, deadzone=0.0)
                    time.sleep(0.015)
                    self.uinput.click("left", 1)
                    time.sleep(0.045)
                    self._last_dictate_xy = (gx, gy)
                    focused_click = True
            self._latched_xy = None
            self._voice_state = "idle"

            to_type = cleaned
            if not focused_click and (now - self._last_dictate_ts) <= 12.0 and self._last_dictate_len > 0 and not cleaned.startswith("\n"):
                to_type = " " + cleaned
            typed = self.keyboard.type_text(to_type)
            if pressed_enter:
                self.keyboard.press_key("enter")
                self._last_dictate_len = 0
            else:
                self._last_dictate_len = typed
            self._last_dictate_ts = time.monotonic()
            return {
                "ok": typed > 0 or pressed_enter,
                "typed": cleaned,
                "chars": typed,
                "pressed_enter": pressed_enter,
                "focused_click": focused_click,
                "nx": round(gx, 4),
                "ny": round(gy, 4),
                "keyboard_error": self.keyboard.error,
            }

    def get_preview_jpeg(self) -> bytes | None:
        self._preview_requested_ts = time.monotonic()
        with self._preview_lock:
            return self._last_preview_jpg

    def get_raw_jpeg(self) -> bytes | None:
        self._raw_requested_ts = time.monotonic()
        with self._preview_lock:
            return self._last_raw_jpg or self._last_preview_jpg

    @staticmethod
    def _annotate_cam(frame: np.ndarray, obs: RawSightObservation | None, tag: str) -> np.ndarray:
        vis = cv2.flip(cv2.resize(frame, (320, 180)), 1)
        h, w = vis.shape[:2]
        if obs is not None:
            for ix, iy in obs.debug_pts.get("irises") or []:
                cv2.circle(vis, (int((1.0 - ix) * w), int(iy * h)), 4, (255, 220, 60), 2)
            for idx, (hx, hy) in enumerate(obs.debug_pts.get("hand") or []):
                color = (0, 255, 130) if idx in (4, 8) else (80, 190, 255)
                cv2.circle(vis, (int((1.0 - hx) * w), int(hy * h)), 4 if idx in (4, 8) else 2, color, -1)
        cv2.putText(vis, tag, (8, 18), cv2.FONT_HERSHEY_SIMPLEX, 0.48, (74, 222, 128), 1, cv2.LINE_AA)
        return vis

    def _render_preview(
        self,
        frame: np.ndarray,
        obs: RawSightObservation,
        st: SightState,
        aux_frame: np.ndarray | None = None,
        aux_obs: RawSightObservation | None = None,
    ) -> None:
        if cv2 is None:
            return
        vis0 = self._annotate_cam(frame, obs, f"CAM {self.camera} | {st.source} ({self.hand_ctl.state})")
        if aux_frame is not None:
            aux_idx = self.hand_camera if self.hand_camera is not None else (
                self.stereo_cameras[1] if len(self.stereo_cameras) >= 2 else -1
            )
            vis = np.hstack([vis0, self._annotate_cam(aux_frame, aux_obs, f"CAM {aux_idx} | dual")])
        else:
            vis = vis0
        ok, buf = cv2.imencode(".jpg", vis, [int(cv2.IMWRITE_JPEG_QUALITY), 74])
        if ok:
            with self._preview_lock:
                self._last_preview_jpg = buf.tobytes()

    def _open_camera(self, idx: int, width: int, height: int, fps: int) -> Any:
        cap = cv2.VideoCapture(idx, cv2.CAP_V4L2) if hasattr(cv2, "CAP_V4L2") else cv2.VideoCapture(idx)
        if not cap.isOpened():
            cap.release()
            cap = cv2.VideoCapture(idx)
        if not cap.isOpened():
            return None
        if hasattr(cv2, "VideoWriter_fourcc"):
            cap.set(cv2.CAP_PROP_FOURCC, cv2.VideoWriter_fourcc(*"MJPG"))
        # Double-buffering (2) prevents V4L2 UVC from dropping every alternate frame at 60 FPS
        # (single-buffering=1 stalls DMA while userspace holds the buffer, halving 60Hz -> 30Hz!).
        cap.set(cv2.CAP_PROP_BUFFERSIZE, 2)
        cap.set(cv2.CAP_PROP_FRAME_WIDTH, width)
        cap.set(cv2.CAP_PROP_FRAME_HEIGHT, height)
        unlocked = unlock_v4l2_fps(idx)
        cap.set(cv2.CAP_PROP_FPS, fps)
        unlocked = unlock_v4l2_fps(idx) or unlocked
        if idx == self.camera:
            self.v4l2_fps_unlocked = unlocked
        return cap

    def _run_aux_loop(self, cam_idx: int) -> None:
        if cv2 is None or self.aux_detector is None:
            return
        cap = self._open_camera(cam_idx, 1280, 720, 30)
        if cap is None:
            return
        self.aux_camera_open = True
        self.aux_camera_res = [
            int(cap.get(cv2.CAP_PROP_FRAME_WIDTH) or 0),
            int(cap.get(cv2.CAP_PROP_FRAME_HEIGHT) or 0),
            int(round(cap.get(cv2.CAP_PROP_FPS) or 0)),
        ]
        period = 1.0 / float(self.fps)
        try:
            while not self._stop.is_set():
                t0 = time.monotonic()
                ok, frame = cap.read()
                if ok and frame is not None:
                    obs = self.aux_detector.process(frame)
                    with self._aux_obs_lock:
                        self._aux_obs = obs
                        self._aux_frame = frame
                rem = period - (time.monotonic() - t0)
                if rem > 0.001:
                    time.sleep(rem)
        finally:
            self.aux_camera_open = False
            cap.release()

    def _run_loop(self) -> None:
        if cv2 is None:
            self.camera_error = "opencv (cv2) not installed"
            return
        cap = self._open_camera(self.camera, 1280, 720, max(self.fps, 60))
        if cap is None:
            # Auto-recover when USB cameras re-enumerate (e.g. BRIO moved from /dev/video2 -> /dev/video0)
            cands: list[tuple[int, int]] = []
            try:
                for p in sorted(Path("/sys/class/video4linux").glob("video*")):
                    idx_s = p.name.removeprefix("video")
                    if not idx_s.isdigit():
                        continue
                    idx = int(idx_s)
                    if idx == self.camera:
                        continue
                    name = (p / "name").read_text(encoding="utf-8", errors="ignore").strip().lower()
                    prio = 0 if "brio" in name else 1
                    cands.append((prio, idx))
            except Exception:
                pass
            for _, cand_idx in sorted(cands):
                cap = self._open_camera(cand_idx, 1280, 720, max(self.fps, 60))
                if cap is not None:
                    self.camera = cand_idx
                    break
        if cap is None:
            self.camera_error = f"failed to open camera index {self.camera}"
            return
        self.camera_open = True
        self.camera_error = None
        self.camera_res = [
            int(cap.get(cv2.CAP_PROP_FRAME_WIDTH) or 0),
            int(cap.get(cv2.CAP_PROP_FRAME_HEIGHT) or 0),
            int(round(cap.get(cv2.CAP_PROP_FPS) or 0)),
        ]
        period = 1.0 / float(self.fps)
        mid_period = 1.0 / 20.0
        idle_period = 1.0 / 10.0
        last_infer_ts = 0.0
        try:
            while not self._stop.is_set():
                t0 = time.monotonic()
                # Use zero-decode cap.grab() so skipped idle V4L2 frames don't burn CPU on MJPG decode!
                if not cap.grab():
                    time.sleep(0.05)
                    continue
                need_hands = (
                    self.hand_ctl.enabled
                    or self.hand_ctl.calibrating
                    or self.fusion.mode in ("hand_ray", "fused")
                )
                full_rate = (
                    need_hands
                    or self.hud_running()
                    or self.control_cursor
                    or self.auto_focus
                )
                mid_rate = (
                    (self._voice_state != "idle")
                    or self.looking_at_hologram
                    or self._in_holo_hit_raw
                    or (t0 - self._preview_requested_ts) <= 3.0
                    or (t0 - self._raw_requested_ts) <= 3.5
                )
                target_period = period if full_rate else (mid_period if mid_rate else idle_period)
                self._check_double_esc(t0)
                if not full_rate and (t0 - last_infer_ts) < target_period:
                    rem = period - (time.monotonic() - t0)
                    if rem > 0.001:
                        time.sleep(rem)
                    continue
                ok, frame = cap.retrieve()
                if not ok or frame is None:
                    time.sleep(0.02)
                    continue
                last_infer_ts = t0
                if need_hands and self.hand_worker is not None and self.hand_worker.active:
                    self.hand_worker.submit(frame, t0)
                obs = self.detector.process(frame, force_hands=(need_hands and self.fusion.mode == "hand_ray"))
                if need_hands and self.hand_worker is not None and self.hand_worker.active:
                    self.hand_worker.apply_latest(obs, obs.ts)
                if self.ir_tracker is not None and self.ir_tracker.active:
                    self.ir_tracker.update_eye_boxes(obs.debug_pts.get("eye_boxes"))
                    ir_s = self.ir_tracker.get_sample(max_age_s=0.25)
                    self.ir_glint_locked = bool(ir_s and ir_s.glint_locked)
                    if ir_s is not None and ir_s.conf >= 0.45 and obs.gaze_feat is not None and len(obs.gaze_feat) >= 2:
                        w_ir = 0.25 if ir_s.glint_locked else 0.15
                        obs.gaze_feat[0] = obs.gaze_feat[0] * (1.0 - w_ir) + ir_s.iris_x * w_ir
                        obs.gaze_feat[1] = obs.gaze_feat[1] * (1.0 - w_ir) + ir_s.iris_y * w_ir
                else:
                    self.ir_glint_locked = False
                with self._aux_obs_lock:
                    aux, aux_fr = self._aux_obs, self._aux_frame
                aux_fresh = aux if (aux is not None and (obs.ts - aux.ts) <= 0.18) else None
                if aux_fresh is not None and (self.hand_camera is not None or aux_fresh.hand_conf > obs.hand_conf):
                    if aux_fresh.hand_conf > 0.35:
                        obs.hand_nx, obs.hand_ny, obs.hand_conf = aux_fresh.hand_nx, aux_fresh.hand_ny, aux_fresh.hand_conf
                        obs.pinch_strength = max(obs.pinch_strength, aux_fresh.pinch_strength)
                        obs.mid_pinch_strength = max(obs.mid_pinch_strength, aux_fresh.mid_pinch_strength)
                        obs.palm_scale = aux_fresh.palm_scale
                        obs.two_finger_scroll = aux_fresh.two_finger_scroll
                        obs.fist_clutch = aux_fresh.fist_clutch
                        obs.open_palm = aux_fresh.open_palm
                        obs.pointing = aux_fresh.pointing
                gaze_aux = aux_fresh if self.hand_camera is None else None
                st = self.fusion.update(obs, aux_obs=gaze_aux)
                self.frames_processed += 1
                now_m = time.monotonic()
                self._fps_ts_deque.append(now_m)
                if len(self._fps_ts_deque) >= 4:
                    dt_win = self._fps_ts_deque[-1] - self._fps_ts_deque[0]
                    if dt_win > 0.05:
                        self.live_fps = round((len(self._fps_ts_deque) - 1) / dt_win, 1)

                # 1. Gaze-Bounded 1:1 Hand Fine-Tuner (pure EV_REL + AT-SPI magnetic aim-assist)
                gaze_xy = (st.gaze_nx, st.gaze_ny) if (st.gaze_nx is not None and st.gaze_ny is not None and st.gaze_conf > 0.25) else None
                # Zero-permission XQueryPointer fallback tracks physical mouse movement & clicks
                # even when /dev/input/by-id/* is restricted to the `input` group!
                xptr_click_xy: tuple[float, float] | None = None
                if (now_m - self._last_xptr_poll_ts) >= 0.04:
                    self._last_xptr_poll_ts = now_m
                    xst = self.cursor_reader.query_state()
                    if xst is not None:
                        xnx, xny, xdown = xst
                        if self._last_xptr_xy is not None:
                            if math.hypot(xnx - self._last_xptr_xy[0], xny - self._last_xptr_xy[1]) > 0.003:
                                self._last_xptr_move_ts = now_m
                        self._last_xptr_xy = (xnx, xny)
                        if xdown and not self._last_xptr_down:
                            xptr_click_xy = (xnx, xny)
                        self._last_xptr_down = xdown

                phys_active = (now_m - max(self.mouse_watcher.last_move_ts, self._last_xptr_move_ts)) < 1.2
                kbd_active = (now_m - self.kbd_watcher.last_key_ts) < 1.6
                snapped = (
                    self.pusher.last_snapped
                    if (self.pusher.last_snapped is not None and (now_m - self.pusher.last_snapped_ts) <= 0.45)
                    else None
                )
                hand_state = self.hand_ctl.update(
                    obs,
                    gaze_xy,
                    now_m,
                    physical_mouse_active=phys_active,
                    keyboard_active=kbd_active,
                    snapped=snapped,
                )
                if hand_state not in ("off", "idle") and self.hand_ctl.fine_xy is not None:
                    st.nx, st.ny = self.hand_ctl.fine_xy
                    st.source = "fused"
                    st.confidence = max(st.confidence, 0.96)

                # 1a. Zero-effort online gaze drift adaptation on intentional physical or snapped clicks
                if self.online_drift and self.calibrator.calibrated and obs.gaze_feat is not None and obs.blink_score < 0.22:
                    click_xy: tuple[float, float] | None = self.hand_ctl.consume_click_xy() or xptr_click_xy
                    if self.mouse_watcher.consume_click() is not None and click_xy is None and not self.pointer_unknown:
                        click_xy = self.cursor_reader.query_norm()
                    if click_xy is not None:
                        self.calibrator.adapt_bias(obs.gaze_feat, click_xy[0], click_xy[1])

                # 1b. Holographic 3D Mouse Eye-Contact Detection (0.14s dwell + 1.4s hold for natural glance-and-talk!)
                hrect = self.hologram_reader.read_rect(max_age_s=1.5)
                self.hologram_rect = hrect
                in_holo_hit = False
                zone = eye_contact_zone(hrect, self.calibrator.err_x, self.calibrator.err_y) if hrect is not None else None
                self.eye_contact_ready = zone is not None
                if gaze_xy is not None and zone is not None:
                    gx, gy = gaze_xy
                    if zone[0] <= gx <= zone[2] and zone[1] <= gy <= zone[3]:
                        in_holo_hit = True
                self._in_holo_hit_raw = in_holo_hit
                if in_holo_hit:
                    if self._hologram_dwell_start <= 0.0:
                        self._hologram_dwell_start = now_m
                    if (now_m - self._hologram_dwell_start) >= 0.30:
                        self._hologram_look_until = now_m + 1.40
                        self._last_hologram_look_ts = now_m
                else:
                    self._hologram_dwell_start = 0.0
                self.looking_at_hologram = (hrect is not None) and (now_m <= self._hologram_look_until)

                # Continuously remember what the user was working on right BEFORE glancing at the 3D mouse!
                if not self.looking_at_hologram and st.confidence >= 0.30:
                    self._last_work_target = {
                        "nx": round(float(st.nx), 4),
                        "ny": round(float(st.ny), 4),
                        "x": int(round(float(st.nx) * self.screen_w)),
                        "y": int(round(float(st.ny) * self.screen_h)),
                        "source": st.source,
                        "snapped": snapped,
                        "ts": round(now_m, 3),
                    }

                if self._voice_state != "idle" and (now_m - self._voice_state_ts) > 6.0:
                    self._voice_state = "idle"
                # 2. Lock-free /dev/shm publish (~0.005 ms)
                self.shm.publish(
                    st,
                    voice_state=self._voice_state,
                    auto_focus=self.auto_focus,
                    hand_state=hand_state,
                    snap_locked=self.hand_ctl.snap_locked,
                    looking_at_hologram=self.looking_at_hologram,
                )

                # 3. Lazy on-demand /preview.jpg & /raw.jpg (clean unannotated camera eye for Mouse Mind!)
                if self.frames_processed <= 3 or (now_m - self._preview_requested_ts) <= 2.5:
                    if self.frames_processed % 3 == 0:
                        self._render_preview(frame, obs, st, aux_frame=aux_fr if aux_fresh else None, aux_obs=aux_fresh)
                if self.frames_processed <= 2 or (now_m - self._raw_requested_ts) <= 3.5:
                    if self.frames_processed % 3 == 0:
                        try:
                            raw_vis = cv2.flip(cv2.resize(frame, (640, 360)), 1)
                            ok_r, buf_r = cv2.imencode(".jpg", raw_vis, [int(cv2.IMWRITE_JPEG_QUALITY), 74])
                            if ok_r:
                                with self._preview_lock:
                                    self._last_raw_jpg = buf_r.tobytes()
                        except Exception:
                            pass

                # 4. Async HTTP push to Ghosthand :8767
                if self.frames_processed % 2 == 0 or st.gesture == "pinch_click":
                    payload = st.to_payload()
                    payload["workspace"] = self.workspace
                    payload["gesture_click"] = self.gesture_click
                    payload["hand_state"] = hand_state
                    with self._push_lock:
                        self._push_pending = payload
                    self._push_event.set()

                # 5. Optional legacy gaze cursor / double-blink focus when hand is idle
                if not self.hand_ctl.enabled or hand_state in ("off", "idle"):
                    if self.control_cursor and st.confidence >= 0.35:
                        self.uinput.move(st.nx, st.ny, deadzone=0.0025)
                        if self.gesture_click and st.gesture == "pinch_click":
                            self.uinput.click()
                    elif self.auto_focus and st.gesture == "double_blink":
                        self.uinput.move(st.nx, st.ny, deadzone=0.0)
                        self._last_focused_xy = (st.nx, st.ny)
                        self._last_dictate_xy = (st.nx, st.ny)
                        self._last_dictate_ts = now_m

                rem = period - (time.monotonic() - t0)
                if rem > 0.001:
                    time.sleep(rem)
        finally:
            self.camera_open = False
            self.rel_mouse.close()
            self.uinput.close()
            cap.release()


class _ThreadingHTTPServer(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True
    allow_reuse_address = True


def _selftest() -> None:
    cal = GazeCalibrator(path=Path("/tmp/ghosthand_sight_selftest_cal.json"))
    cal.reset()
    pts = [
        ([0.2, 0.2, -0.2, -0.2, -0.4, -0.4], 0.1, 0.1),
        ([0.8, 0.2, 0.2, -0.2, 0.4, -0.4], 0.9, 0.1),
        ([0.5, 0.5, 0.0, 0.0, 0.0, 0.0], 0.5, 0.5),
        ([0.2, 0.8, -0.2, 0.2, -0.4, 0.4], 0.1, 0.9),
        ([0.8, 0.8, 0.2, 0.2, 0.4, 0.4], 0.9, 0.9),
    ]
    for feat, sx, sy in pts:
        cal.add_sample(feat, sx, sy)
    sol = cal.solve()
    assert sol["ok"] and sol["rmse_norm"] < 0.03, f"calibration failed: {sol}"
    eng = SightFusionEngine(mode="eyes_pinch", calibrator=cal)
    st1 = eng.update(RawSightObservation(ts=1.0, gaze_feat=[0.8, 0.2, 0.2, -0.2, 0.4, -0.4], gaze_conf=0.94, pinch_strength=0.1))
    assert st1.source == "gaze" and st1.nx > 0.78 and st1.ny < 0.22, st1
    st2 = eng.update(RawSightObservation(ts=1.05, gaze_feat=[0.8, 0.2, 0.2, -0.2, 0.4, -0.4], gaze_conf=0.94, pinch_strength=0.85))
    assert st2.gesture == "pinch_click", st2
    cal.reset()
    mp_det = MediaPipeTasksSightDetector()
    print(json.dumps({"ok": True, "mediapipe_tasks_ready": mp_det.available, "calibration": sol}, indent=2))


def main() -> None:
    ap = argparse.ArgumentParser(description="Ghosthand Sight (MediaPipe Tasks Eye-Gaze + Hand Fine-Tuner)")
    ap.add_argument("--camera", type=int, default=DEFAULT_CAMERA)
    ap.add_argument("--hand-camera", type=int, default=None)
    ap.add_argument("--ir-camera", type=int, default=None)
    ap.add_argument("--stereo-cameras", default="")
    ap.add_argument("--ghosthand-url", default=DEFAULT_GHOSTHAND_URL)
    ap.add_argument("--workspace", choices=["desktop", "ghost"], default="desktop")
    ap.add_argument("--host", default="127.0.0.1")
    ap.add_argument("--port", type=int, default=DEFAULT_PORT)
    ap.add_argument("--mode", choices=["eyes_pinch", "hand_ray", "fused"], default="eyes_pinch")
    ap.add_argument("--fps", type=int, default=30)
    ap.add_argument("--gesture-click", action="store_true")
    ap.add_argument("--no-hand-control", action="store_true")
    ap.add_argument("--no-gaze-jump", action="store_true")
    ap.add_argument("--selftest", action="store_true")
    args = ap.parse_args()

    if args.selftest:
        _selftest()
        return

    stereo = [int(x.strip()) for x in args.stereo_cameras.split(",") if x.strip().isdigit()]
    daemon = SightDaemon(
        camera=stereo[0] if stereo else args.camera,
        hand_camera=args.hand_camera,
        stereo_cameras=stereo,
        ghosthand_url=args.ghosthand_url,
        workspace=args.workspace,
        mode=args.mode,
        fps=args.fps,
        gesture_click=args.gesture_click,
        hand_control=(False if args.no_hand_control else None),
        gaze_jump=(not args.no_gaze_jump),
        ir_camera=args.ir_camera,
    )
    daemon.start()

    class Handler(http.server.BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"
        disable_nagle_algorithm = True

        def log_message(self, format: str, *a: Any) -> None:  # noqa: A002
            return

        def _cors(self) -> None:
            self.send_header("Access-Control-Allow-Origin", "*")
            self.send_header("Access-Control-Allow-Methods", "GET, POST, OPTIONS")
            self.send_header("Access-Control-Allow-Headers", "Content-Type")

        def do_OPTIONS(self) -> None:
            self.send_response(204)
            self._cors()
            self.send_header("Content-Length", "0")
            self.end_headers()

        def _json(self, code: int, obj: Any) -> None:
            raw = json.dumps(obj).encode("utf-8")
            self.send_response(code)
            self._cors()
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(raw)))
            self.end_headers()
            self.wfile.write(raw)

        def do_GET(self) -> None:
            p = self.path.split("?", 1)[0]
            if p == "/health":
                self._json(200, {
                    "ok": True,
                    "backend": daemon.backend_name,
                    "mode": daemon.fusion.mode,
                    "calibrated": daemon.calibrator.calibrated,
                    "rmse_norm": daemon.calibrator.rmse,
                    "gaze_err_x": daemon.calibrator.err_x,
                    "gaze_err_y": daemon.calibrator.err_y,
                    "eye_contact_ready": daemon.eye_contact_ready,
                    "camera_open": daemon.camera_open,
                    "camera_error": daemon.camera_error,
                    "camera_res": daemon.camera_res,
                    "frames_processed": daemon.frames_processed,
                    "live_fps": daemon.live_fps,
                    "last_push_ok": daemon.last_push_ok,
                    "face_detected": daemon.fusion.state.gaze_conf > 0.2,
                    "face_cam0": daemon.fusion.face_cam0,
                    "face_cam1": daemon.fusion.face_cam1,
                    "hand_detected": daemon.fusion.state.hand_conf > 0.35,
                    "aux_camera_open": daemon.aux_camera_open,
                    "aux_camera_res": daemon.aux_camera_res,
                    "screen": [daemon.screen_w, daemon.screen_h],
                    "hud_running": daemon.hud_running(),
                    "pill_running": daemon.pill_running(),
                    "hand_control": daemon.hand_ctl.enabled,
                    "engage_mode": daemon.hand_ctl.engage_mode,
                    "online_drift": daemon.online_drift,
                    "gaze_bias": [round(daemon.calibrator.bias_x, 4), round(daemon.calibrator.bias_y, 4)],
                    "gaze_adapt_count": daemon.calibrator.adapt_count,
                    "hand_calibrated": daemon.hand_calibrator.calibrated,
                    "hand_calibration": daemon.hand_calibrator.summary(),
                    "gaze_jump": daemon.hand_ctl.gaze_jump,
                    "hand_state": daemon.hand_ctl.state,
                    "hand_sensitivity": daemon.hand_ctl.sensitivity,
                    "pinch_threshold": daemon.hand_ctl.pinch_threshold,
                    "magnetic_snap": daemon.hand_ctl.magnetic_snap,
                    "snap_locked": daemon.hand_ctl.snap_locked,
                    "snap_label": daemon.hand_ctl.snap_label,
                    "hand_metrics": daemon.hand_ctl.metrics(),
                    "parallel_hand": bool(daemon.hand_worker and daemon.hand_worker.active),
                    "v4l2_fps_unlocked": daemon.v4l2_fps_unlocked,
                    "ir_active": bool(daemon.ir_tracker and daemon.ir_tracker.active),
                    "ir_frames": daemon.ir_tracker.frames if daemon.ir_tracker else 0,
                    "ir_glint_locked": daemon.ir_glint_locked,
                    "control_cursor": daemon.control_cursor,
                    "auto_focus": daemon.auto_focus,
                    "voice_state": daemon._voice_state,
                    "hologram_active": daemon.hologram_rect is not None,
                    "hologram_rect": [round(v, 4) for v in daemon.hologram_rect] if daemon.hologram_rect else None,
                    "looking_at_hologram": daemon.looking_at_hologram,
                    "last_work_target": daemon._last_work_target,
                    "gesture_click": daemon.gesture_click,
                    "double_esc_count": daemon.double_esc_count,
                    "uinput_error": daemon.uinput.error,
                    "raw_gaze_feat": [round(v, 4) for v in daemon.fusion.state.last_gaze_feat]
                    if daemon.fusion.state.last_gaze_feat
                    else None,
                })
                return
            if p == "/pointer":
                self._json(200, {"ok": True, "pointer": daemon.fusion.state.to_payload()})
                return
            if p == "/preview.jpg":
                jpg = daemon.get_preview_jpeg()
                if not jpg:
                    self._json(503, {"ok": False, "error": "no camera frame yet"})
                    return
                self.send_response(200)
                self._cors()
                self.send_header("Content-Type", "image/jpeg")
                self.send_header("Cache-Control", "no-store")
                self.send_header("Content-Length", str(len(jpg)))
                self.end_headers()
                self.wfile.write(jpg)
                return
            if p == "/raw.jpg":
                jpg = daemon.get_raw_jpeg()
                if not jpg:
                    self._json(503, {"ok": False, "error": "no camera frame yet"})
                    return
                self.send_response(200)
                self._cors()
                self.send_header("Content-Type", "image/jpeg")
                self.send_header("Cache-Control", "no-store")
                self.send_header("Content-Length", str(len(jpg)))
                self.end_headers()
                self.wfile.write(jpg)
                return
            if p == "/overlay/hud":
                self._json(200, daemon.set_hud_overlay(not daemon.hud_running()))
                return
            if p == "/overlay/pill":
                self._json(200, daemon.set_pill_overlay(not daemon.pill_running()))
                return
            if p == "/overlay/calibrate":
                self._json(200, daemon.launch_fullscreen_calibration(recenter_only=False))
                return
            if p == "/overlay/recenter":
                self._json(200, daemon.launch_fullscreen_calibration(recenter_only=True))
                return
            if p == "/overlay/hand_calibrate":
                self._json(200, daemon.launch_hand_calibration())
                return
            self._json(404, {"ok": False, "error": "not found"})

        def do_POST(self) -> None:
            p = self.path.split("?", 1)[0]
            cl = int(self.headers.get("Content-Length") or 0)
            body = json.loads(self.rfile.read(cl).decode("utf-8")) if cl > 0 else {}
            if p == "/calibrate/point":
                if not body.get("feat"):
                    time.sleep(CAL_SAMPLE_S)  # a longer look averages out blinks and eye flicker
                feat = body.get("feat") or daemon.fusion.get_averaged_gaze_feat(max_age_s=CAL_SAMPLE_S)
                aux_feat = daemon.fusion.get_averaged_aux_gaze_feat(max_age_s=CAL_SAMPLE_S)
                if not feat and not aux_feat:
                    self._json(200, {"ok": False, "error": "No eyes/face detected — make sure your face is visible and lit."})
                    return
                n0 = daemon.calibrator.add_sample(feat, float(body["nx"]), float(body["ny"])) if feat else 0
                n1 = daemon.aux_calibrator.add_sample(aux_feat, float(body["nx"]), float(body["ny"])) if aux_feat else 0
                self._json(200, {"ok": True, "samples": max(n0, n1), "cam0_samples": n0, "cam1_samples": n1})
                return
            if p == "/calibrate/solve":
                sol0 = daemon.calibrator.solve()
                sol1 = daemon.aux_calibrator.solve()
                if sol0.get("ok") or sol1.get("ok"):
                    rmses = [s["rmse_norm"] for s in (sol0, sol1) if s.get("ok") and s.get("rmse_norm") is not None]
                    self._json(200, {
                        "ok": True,
                        "rmse_norm": round(float(np.mean(rmses)), 4) if rmses else 0.0,
                        "cam0": sol0,
                        "cam1": sol1,
                    })
                else:
                    self._json(200, sol0)
                return
            if p == "/calibrate/reset":
                daemon.calibrator.start_over()
                daemon.aux_calibrator.start_over()
                self._json(200, {"ok": True})
                return
            if p == "/calibrate/recenter":
                feat = body.get("feat") or daemon.fusion.get_averaged_gaze_feat(max_age_s=0.5)
                aux_feat = daemon.fusion.get_averaged_aux_gaze_feat(max_age_s=0.5)
                tx, ty = float(body.get("nx", 0.5)), float(body.get("ny", 0.5))
                r0 = daemon.calibrator.recenter(feat, tx, ty) if feat else {"ok": False}
                r1 = daemon.aux_calibrator.recenter(aux_feat, tx, ty) if aux_feat else {"ok": False}
                self._json(200, {"ok": bool(r0.get("ok") or r1.get("ok")), "cam0": r0, "cam1": r1})
                return
            if p == "/calibrate/adapt":
                feat = body.get("feat") or daemon.fusion.get_averaged_gaze_feat(max_age_s=0.45)
                if not feat or "nx" not in body or "ny" not in body:
                    self._json(200, {"ok": False, "error": "need fresh gaze feat and nx, ny"})
                    return
                res = daemon.calibrator.adapt_bias(
                    feat,
                    float(body["nx"]),
                    float(body["ny"]),
                    alpha=float(body.get("alpha", 0.08)),
                )
                self._json(200, res)
                return
            if p == "/calibrate/hand/start":
                daemon.hand_ctl.calibrating = True
                self._json(200, {"ok": True, "calibrating": True})
                return
            if p == "/calibrate/hand/stop":
                daemon.hand_ctl.calibrating = False
                daemon.hand_ctl.reset()
                self._json(200, {"ok": True, "calibrating": False})
                return
            if p == "/calibrate/hand/solve":
                box_pts = [(float(pt[0]), float(pt[1])) for pt in (body.get("box_pts") or []) if len(pt) >= 2]
                open_d = [float(v) for v in (body.get("open_pinch_dists") or [])]
                mid_d = [float(v) for v in (body.get("open_mid_dists") or [])]
                closed_d = [float(v) for v in (body.get("closed_pinch_dists") or [])]
                ps_list = [float(v) for v in (body.get("palm_scales") or [])]
                res = daemon.hand_calibrator.fit_from_session(
                    box_pts=box_pts,
                    open_pinch_dists=open_d,
                    open_mid_dists=mid_d,
                    closed_pinch_dists=closed_d,
                    palm_scales=ps_list,
                )
                daemon.hand_ctl.calibrating = False
                daemon.hand_ctl.reset()
                self._json(200, res)
                return
            if p == "/calibrate/hand/reset":
                daemon.hand_calibrator.reset()
                daemon.hand_ctl.reset()
                self._json(200, {"ok": True, **daemon.hand_calibrator.summary()})
                return
            if p == "/uinput/dictate":
                self._json(200, daemon.dictate_at_gaze(
                    str(body.get("text") or ""),
                    click_to_focus=bool(body.get("click_to_focus", True)),
                    auto_enter=bool(body.get("auto_enter", False)),
                    nx=body.get("nx"),
                    ny=body.get("ny"),
                ))
                return
            if p == "/uinput/click":
                gx, gy, _ = daemon.get_target_xy(body.get("nx"), body.get("ny"))
                daemon.uinput.move(gx, gy, deadzone=0.0)
                time.sleep(0.015)
                ok = daemon.uinput.click(str(body.get("button") or "left"), int(body.get("count") or 1))
                daemon._latched_xy = None
                self._json(200, {"ok": ok, "nx": round(gx, 4), "ny": round(gy, 4), "error": daemon.uinput.error})
                return
            if p == "/uinput/scroll":
                gx, gy, _ = daemon.get_target_xy(body.get("nx"), body.get("ny"))
                daemon.uinput.move(gx, gy, deadzone=0.0)
                time.sleep(0.015)
                ok = daemon.rel_mouse.scroll_hires(int(body.get("ticks") or -4) * 120)
                self._json(200, {"ok": ok, "nx": round(gx, 4), "ny": round(gy, 4)})
                return
            if p == "/uinput/key":
                ok = daemon.keyboard.press_key(
                    str(body.get("key") or "enter"),
                    count=int(body.get("count") or 1),
                    ctrl=bool(body.get("ctrl", False)),
                )
                self._json(200, {"ok": ok, "error": daemon.keyboard.error})
                return
            if p == "/voice_state":
                self._json(200, daemon.set_voice_state(str(body.get("state") or "idle"), latch=bool(body.get("latch", False))))
                return
            if p == "/mode":
                mode = str(body.get("mode") or daemon.fusion.mode or "eyes_pinch")
                if mode not in ("eyes_pinch", "hand_ray", "fused"):
                    self._json(400, {"ok": False, "error": "invalid mode"})
                    return
                daemon.fusion.mode = mode
                if "gesture_click" in body:
                    daemon.gesture_click = bool(body["gesture_click"])
                if "control_cursor" in body:
                    daemon.control_cursor = bool(body["control_cursor"])
                if "auto_focus" in body:
                    daemon.set_auto_focus(bool(body["auto_focus"]))
                if "hand_control" in body:
                    en = bool(body["hand_control"])
                    daemon.hand_ctl.enabled = en
                    if not en:
                        daemon.hand_ctl.reset()
                    daemon.set_pill_overlay(en)
                if "gaze_jump" in body:
                    daemon.hand_ctl.gaze_jump = bool(body["gaze_jump"])
                if "hand_sensitivity" in body:
                    daemon.hand_ctl.sensitivity = max(0.35, min(2.5, float(body["hand_sensitivity"])))
                if "pinch_threshold" in body:
                    daemon.hand_ctl.pinch_threshold = max(0.45, min(0.92, float(body["pinch_threshold"])))
                if "magnetic_snap" in body:
                    daemon.hand_ctl.magnetic_snap = bool(body["magnetic_snap"])
                if "engage_mode" in body:
                    em = str(body["engage_mode"]).strip().lower()
                    if em in ("intent", "clutch", "instant"):
                        daemon.hand_ctl.engage_mode = em
                if "online_drift" in body:
                    daemon.online_drift = bool(body["online_drift"])
                daemon.save_prefs()
                self._json(200, {
                    "ok": True,
                    "mode": mode,
                    "gesture_click": daemon.gesture_click,
                    "control_cursor": daemon.control_cursor,
                    "auto_focus": daemon.auto_focus,
                    "hand_control": daemon.hand_ctl.enabled,
                    "engage_mode": daemon.hand_ctl.engage_mode,
                    "online_drift": daemon.online_drift,
                    "hand_calibrated": daemon.hand_calibrator.calibrated,
                    "hand_calibration": daemon.hand_calibrator.summary(),
                    "gaze_jump": daemon.hand_ctl.gaze_jump,
                    "hand_sensitivity": daemon.hand_ctl.sensitivity,
                    "pinch_threshold": daemon.hand_ctl.pinch_threshold,
                    "magnetic_snap": daemon.hand_ctl.magnetic_snap,
                })
                return
            if p == "/overlay/hud":
                self._json(200, daemon.set_hud_overlay(bool(body.get("enabled", not daemon.hud_running()))))
                return
            if p == "/overlay/pill":
                self._json(200, daemon.set_pill_overlay(bool(body.get("enabled", not daemon.pill_running()))))
                return
            if p == "/overlay/calibrate":
                self._json(200, daemon.launch_fullscreen_calibration(recenter_only=False))
                return
            if p == "/overlay/recenter":
                self._json(200, daemon.launch_fullscreen_calibration(recenter_only=True))
                return
            if p == "/overlay/hand_calibrate":
                self._json(200, daemon.launch_hand_calibration())
                return
            self._json(404, {"ok": False, "error": "not found"})

    srv = _ThreadingHTTPServer((args.host, args.port), Handler)
    shutdown_started = threading.Event()

    def _request_shutdown(_signum: int, _frame: Any) -> None:
        if shutdown_started.is_set():
            return
        shutdown_started.set()
        daemon._stop.set()
        daemon._push_event.set()
        threading.Thread(target=srv.shutdown, daemon=True).start()

    signal.signal(signal.SIGTERM, _request_shutdown)
    signal.signal(signal.SIGINT, _request_shutdown)
    print(f"Ghosthand Sight ({daemon.backend_name}) ready on http://{args.host}:{args.port} -> {args.ghosthand_url}", flush=True)
    try:
        srv.serve_forever(poll_interval=0.2)
    finally:
        srv.server_close()
        daemon.stop()


if __name__ == "__main__":
    main()
