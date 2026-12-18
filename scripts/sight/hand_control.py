"""Full-Screen Velocity-Adaptive Air Trackpad with Optional Gaze-Zone Jump & AT-SPI Magnetic Snap.

Hybrid Wayland control:
  1. Optional 1-shot EV_ABS Gaze-Zone Jump (`UinputAbsolutePointer`) on hand-raise or intentional
     sustained Fist re-aim (>= 180 ms hold).
  2. Pure EV_REL velocity-adaptive air-trackpad (`UinputRelativeMouse`) scaled to the user's
     calibrated personal comfort box — reaches 100% of the full monitor (0..4096 x 0..1152)
     with zero invisible walls, sub-pixel sniper damping at low speed, and effortless full-width
     sweeps at higher speed.
  3. Personal calibrated pinch distances + temporal gesture debouncing (zero accidental clicks,
     scrolls, right-clicks, or single-frame fist teleports) + AT-SPI magnetic aim-assist.
"""
from __future__ import annotations

import math
from typing import Any

from .detectors import RawSightObservation
from .filters import OneEuroFilter2D
from .hand_calibrator import HandCalibrator
from .ipc import HAND_STATE_NAMES
from .uinput_io import UinputAbsolutePointer, UinputRelativeMouse


def _extract_snap_target(snapped: dict[str, Any] | None) -> tuple[float, float, str] | None:
    """Parse (cx_px, cy_px, label) from a Ghosthand AT-SPI snapped control dict."""
    if not isinstance(snapped, dict):
        return None
    cx, cy = snapped.get("cx"), snapped.get("cy")
    if not (isinstance(cx, (int, float)) and isinstance(cy, (int, float))):
        center = snapped.get("center")
        if isinstance(center, dict) and isinstance(center.get("x"), (int, float)) and isinstance(center.get("y"), (int, float)):
            cx, cy = center["x"], center["y"]
        else:
            frame = snapped.get("frame")
            if isinstance(frame, dict) and float(frame.get("w") or 0) > 0 and float(frame.get("h") or 0) > 0:
                cx = float(frame.get("x") or 0) + float(frame["w"]) * 0.5
                cy = float(frame.get("y") or 0) + float(frame["h"]) * 0.5
            else:
                return None
    label = str(snapped.get("label") or snapped.get("role") or "").strip()[:40]
    return float(cx), float(cy), label


class HandTrackpadController:
    """Full-screen velocity-adaptive pure EV_REL air trackpad backed by `HandCalibrator`."""

    STATES = HAND_STATE_NAMES

    def __init__(
        self,
        abs_ptr: UinputAbsolutePointer,
        rel_mouse: UinputRelativeMouse,
        *,
        calibrator: HandCalibrator | None = None,
        screen_w: int = 4096,
        screen_h: int = 1152,
        enabled: bool = True,
        gaze_jump: bool = True,
        sensitivity: float = 1.0,
        pinch_threshold: float = 0.68,
        magnetic_snap: bool = True,
        engage_mode: str = "intent",
    ) -> None:
        self.abs_ptr = abs_ptr
        self.rel_mouse = rel_mouse
        self.calibrator = calibrator or HandCalibrator()
        self.screen_w = max(640, int(screen_w))
        self.screen_h = max(480, int(screen_h))
        self.enabled = bool(enabled)
        self.gaze_jump = bool(gaze_jump)
        self.sensitivity = max(0.35, min(2.5, float(sensitivity)))
        self.pinch_threshold = max(0.45, min(0.92, float(pinch_threshold)))
        self.magnetic_snap = bool(magnetic_snap)
        self.engage_mode = engage_mode if engage_mode in ("intent", "clutch", "instant") else "intent"
        self.calibrating: bool = False  # Pauses OS pointer emission during interactive wizard

        self._filter = OneEuroFilter2D(min_cutoff=1.45, beta=0.18)
        self._cur_px: tuple[float, float] | None = None
        self._cur_xy: tuple[float, float] | None = None
        self._rel_rem_x = 0.0
        self._rel_rem_y = 0.0
        self._prev_hand_xy: tuple[float, float] | None = None
        self._prev_hand_ts: float = 0.0
        self._prev_scroll_xy: tuple[float, float] | None = None
        self._scroll_acc_y = 0.0
        self._scroll_acc_x = 0.0

        self._hand_seen_frames = 0
        self._last_hand_ts = 0.0
        self._reanchor_armed = True
        self._fist_streak = 0
        self._fist_clicked = False
        self._scroll_streak = 0
        self._pinch_streak = 0
        self._flash_state: str | None = None
        self._flash_until = 0.0

        self._pinch_down = False
        self._pinch_start_ts = 0.0
        self._pre_pinch_snapped = False
        self._dragging = False
        self._last_rclick_ts = 0.0

        self.snap_locked: bool = False
        self.snap_label: str = ""
        self.face_guard_active: bool = False
        self.keyboard_guard_active: bool = False
        self._last_click_xy: tuple[float, float] | None = None
        self._last_metrics: dict[str, Any] = {
            "hand_detected": False,
            "hand_nx": None,
            "hand_ny": None,
            "pinch": 0.0,
            "mid_pinch": 0.0,
            "pinch_dist": 0.0,
            "mid_pinch_dist": 0.0,
            "palm_scale": 0.14,
            "fist": False,
            "scroll": False,
            "snap_locked": False,
            "snap_label": "",
            "calibrated": self.calibrator.calibrated,
        }
        self.state: str = "idle" if enabled else "off"

    @property
    def fine_xy(self) -> tuple[float, float] | None:
        return self._cur_xy

    def metrics(self) -> dict[str, Any]:
        return dict(self._last_metrics)

    def _release_drag(self) -> None:
        if self._dragging:
            self.rel_mouse.set_left_button(False)
            self._dragging = False

    def reset(self) -> None:
        self._release_drag()
        self._filter.reset()
        self._cur_px = None
        self._cur_xy = None
        self._rel_rem_x = 0.0
        self._rel_rem_y = 0.0
        self._prev_hand_xy = None
        self._prev_hand_ts = 0.0
        self._prev_scroll_xy = None
        self._scroll_acc_y = 0.0
        self._scroll_acc_x = 0.0
        self._pinch_down = False
        self._pre_pinch_snapped = False
        self._fist_streak = 0
        self._fist_clicked = False
        self._scroll_streak = 0
        self._pinch_streak = 0
        self._hand_seen_frames = 0
        self._reanchor_armed = True
        self.snap_locked = False
        self.snap_label = ""

    def _emit_rel_delta(self, dx_px: float, dy_px: float) -> None:
        """Emit pure EV_REL delta with sub-pixel residual preservation and full-screen tracking."""
        if self._cur_px is None:
            self._cur_px = (self.screen_w * 0.5, self.screen_h * 0.5)
        step_x = dx_px + self._rel_rem_x
        step_y = dy_px + self._rel_rem_y
        ix = int(round(step_x))
        iy = int(round(step_y))
        self._rel_rem_x = step_x - ix
        self._rel_rem_y = step_y - iy
        if ix != 0 or iy != 0:
            self.rel_mouse.move_rel(ix, iy)
        new_px = max(0.0, min(float(self.screen_w), self._cur_px[0] + ix))
        new_py = max(0.0, min(float(self.screen_h), self._cur_px[1] + iy))
        self._cur_px = (new_px, new_py)
        self._cur_xy = (new_px / float(self.screen_w), new_py / float(self.screen_h))

    def _emit_rel_to(self, target_px: float, target_py: float) -> None:
        target_px = max(0.0, min(float(self.screen_w), float(target_px)))
        target_py = max(0.0, min(float(self.screen_h), float(target_py)))
        if self._cur_px is None:
            self._cur_px = (target_px, target_py)
            self._cur_xy = (target_px / float(self.screen_w), target_py / float(self.screen_h))
            return
        self._emit_rel_delta(target_px - self._cur_px[0], target_py - self._cur_px[1])

    def _jump_to_gaze(self, hx: float, hy: float, gaze_xy: tuple[float, float] | None, now: float, *, force_abs: bool = True) -> None:
        """1-shot optional Gaze-Zone Jump; initializes relative trackpad cleanly without trapping cursor."""
        self._prev_hand_xy = (hx, hy)
        self._prev_hand_ts = now
        self._rel_rem_x = 0.0
        self._rel_rem_y = 0.0
        self._pre_pinch_snapped = False
        self.snap_locked = False
        self.snap_label = ""
        if gaze_xy is not None and force_abs:
            cx = max(0.0, min(1.0, float(gaze_xy[0]))) * self.screen_w
            cy = max(0.18, min(0.82, float(gaze_xy[1]))) * self.screen_h
            self._cur_px = (cx, cy)
            nx = cx / float(self.screen_w)
            ny = cy / float(self.screen_h)
            self._cur_xy = (nx, ny)
            self.abs_ptr.move(nx, ny, deadzone=0.0)
            self._flash_state = "gaze_jump"
            self._flash_until = now + 0.35
        elif self._cur_px is None:
            cx = self.screen_w * 0.5
            cy = self.screen_h * 0.5
            self._cur_px = (cx, cy)
            self._cur_xy = (0.5, 0.5)

    def _record_metrics(self, obs: RawSightObservation, ps: float, pinch: float, mid_pinch: float, detected: bool) -> None:
        self._last_metrics = {
            "hand_detected": detected,
            "hand_nx": round(float(obs.hand_nx), 4) if (detected and obs.hand_nx is not None) else None,
            "hand_ny": round(float(obs.hand_ny), 4) if (detected and obs.hand_ny is not None) else None,
            "pinch": round(float(pinch), 3),
            "mid_pinch": round(float(mid_pinch), 3),
            "pinch_dist": round(float(obs.pinch_dist), 4),
            "mid_pinch_dist": round(float(obs.mid_pinch_dist), 4),
            "palm_scale": round(float(ps), 3),
            "fist": bool(obs.fist_clutch),
            "scroll": bool(obs.two_finger_scroll),
            "snap_locked": bool(self.snap_locked),
            "snap_label": self.snap_label,
            "face_guard": bool(self.face_guard_active),
            "keyboard_guard": bool(self.keyboard_guard_active),
            "palm_facing": bool(obs.palm_facing),
            "engage_mode": self.engage_mode,
            "calibrated": self.calibrator.calibrated,
        }

    def consume_click_xy(self) -> tuple[float, float] | None:
        """Return and clear the normalized (nx, ny) of the latest snapped pinch-click."""
        xy = self._last_click_xy
        self._last_click_xy = None
        return xy

    @staticmethod
    def _is_touching_face_or_beard(obs: RawSightObservation, ps: float) -> bool:
        """Suppress hand interaction when touching face/chin/beard (hand inside face+beard box at face depth)."""
        if obs.face_box is None or obs.hand_nx is None or obs.hand_ny is None:
            return False
        fx0, fy0, fx1, fy1 = obs.face_box
        fw = max(0.08, fx1 - fx0)
        fh = max(0.10, fy1 - fy0)
        hx, hy = float(obs.hand_nx), float(obs.hand_ny)
        # Generous padding around cheeks + extended downward zone covering chin, beard, and neck
        in_face_beard = (
            (fx0 - fw * 0.38) <= hx <= (fx1 + fw * 0.38)
            and (fy0 - fh * 0.15) <= hy <= (fy1 + fh * 0.65)
        )
        if not in_face_beard:
            return False
        # Depth check: a hand touching beard/face is at face depth (palm_scale <= face_width * 0.98);
        # a hand extended well forward toward the camera has much larger palm_scale.
        return ps <= (fw * 0.98)

    def update(
        self,
        obs: RawSightObservation,
        gaze_xy: tuple[float, float] | None,
        now: float,
        *,
        physical_mouse_active: bool = False,
        keyboard_active: bool = False,
        snapped: dict[str, Any] | None = None,
    ) -> str:
        has_hand = obs.hand_nx is not None and obs.hand_ny is not None and obs.hand_conf > 0.35
        ps = max(0.055, min(0.38, float(obs.palm_scale or self.calibrator.median_palm_scale)))
        pinch = self.calibrator.score_pinch(obs.pinch_dist if obs.pinch_dist > 0.0 else None, obs.pinch_strength) if has_hand else 0.0
        mid_pinch = self.calibrator.score_mid_pinch(obs.mid_pinch_dist if obs.mid_pinch_dist > 0.0 else None, obs.mid_pinch_strength) if has_hand else 0.0

        # Beard / chin / face-touch guard (never triggers while calibrating so wizard always sees hand)
        self.face_guard_active = False
        self.keyboard_guard_active = bool(keyboard_active)
        if has_hand and not self.calibrating:
            if ps < 0.068 or self._is_touching_face_or_beard(obs, ps):
                self.face_guard_active = True
                has_hand = False

        # During interactive Hand Calibration wizard: record live metrics, never move/click OS cursor!
        if self.calibrating:
            self._release_drag()
            self._record_metrics(obs, ps, pinch, mid_pinch, has_hand)
            self.state = "idle"
            return self.state

        if not self.enabled:
            self._release_drag()
            self.snap_locked = False
            self.snap_label = ""
            self._record_metrics(obs, ps, pinch, mid_pinch, has_hand)
            self.state = "off"
            return self.state

        if physical_mouse_active or keyboard_active:
            self._release_drag()
            self._reanchor_armed = True
            self._prev_hand_xy = None
            self._hand_seen_frames = 0
            self.snap_locked = False
            self.snap_label = ""
            self._record_metrics(obs, ps, pinch, mid_pinch, has_hand)
            self.state = "idle"
            return self.state

        if not has_hand:
            absent_s = (now - self._last_hand_ts) if self._last_hand_ts > 0.0 else 99.0
            if absent_s > 0.24:
                self._release_drag()
                self._pinch_down = False
                self._pre_pinch_snapped = False
                self._fist_streak = 0
                self._fist_clicked = False
                self._scroll_streak = 0
                self._pinch_streak = 0
                self._hand_seen_frames = 0
                self._prev_hand_xy = None
            if absent_s > 0.65:
                self._reanchor_armed = True
            self.snap_locked = False
            self.snap_label = ""
            self._record_metrics(obs, ps, 0.0, 0.0, False)
            self.state = "idle"
            return self.state

        self._last_hand_ts = now
        self._hand_seen_frames += 1

        hx, hy = self._filter.filter(float(obs.hand_nx), float(obs.hand_ny), now)  # type: ignore[arg-type]
        box_w = self.calibrator.box_w
        box_h = self.calibrator.box_h

        # Compute frame-to-frame motion in comfort-box units BEFORE updating _prev_hand_xy
        if self._prev_hand_xy is not None and now > self._prev_hand_ts:
            dt = max(0.008, min(0.20, now - self._prev_hand_ts))
            dhx = hx - self._prev_hand_xy[0]
            dhy = hy - self._prev_hand_xy[1]
            ux = dhx / box_w
            uy = dhy / box_h
            box_speed = math.hypot(ux, uy) / dt
        else:
            dt = 0.0167
            ux, uy, box_speed = 0.0, 0.0, 0.0

        # 1. Debounced Fist -> Right Click (10 consecutive frames ~165ms, freezes aim while closed!)
        if obs.fist_clutch and not self._dragging and not self._pinch_down:
            self._fist_streak += 1
            self._scroll_streak = 0
            self._prev_hand_xy = (hx, hy)
            self._prev_hand_ts = now
            if self._fist_streak >= 10 and not self._fist_clicked and (now - self._last_rclick_ts) >= 0.65:
                self._fist_clicked = True
                self._last_rclick_ts = now
                self.rel_mouse.click("right", 1)
                self._flash_state = "right_click"
                self._flash_until = now + 0.38
                self._record_metrics(obs, ps, pinch, mid_pinch, True)
                self.state = "right_click"
                return self.state
            if self._fist_streak >= 4:
                self._record_metrics(obs, ps, pinch, mid_pinch, True)
                self.state = "right_click" if (self._flash_state == "right_click" and now < self._flash_until) else "freeze"
                return self.state
        else:
            self._fist_streak = 0
            if self._fist_clicked:
                self._fist_clicked = False
                self._prev_hand_xy = (hx, hy)
                self._prev_hand_ts = now

        # 2. Fresh hand raise -> intent/clutch gate prevents random gestures or reaches from hijacking cursor
        if self._reanchor_armed:
            engage_ready = False
            if self.engage_mode == "instant":
                engage_ready = self._hand_seen_frames >= 5
            elif self.engage_mode == "clutch":
                # Explicit clutch: upright facing palm + deliberate open-palm or pinch hold for 5 frames
                clutch_pose = bool(obs.palm_facing) and (bool(obs.open_palm) or pinch >= max(0.32, self.pinch_threshold - 0.25))
                if not clutch_pose:
                    self._hand_seen_frames = 0
                engage_ready = clutch_pose and self._hand_seen_frames >= 5
            else:
                # Default "intent": upright palm facing camera + steady entry speed (<1.6 box/s) for 8 frames (~133ms)
                steady_intent = bool(obs.palm_facing) and (box_speed < 1.6)
                if not steady_intent:
                    self._hand_seen_frames = max(0, self._hand_seen_frames - 2)
                engage_ready = steady_intent and self._hand_seen_frames >= 8
            if not engage_ready:
                self._prev_hand_xy = (hx, hy)
                self._prev_hand_ts = now
                self._record_metrics(obs, ps, pinch, mid_pinch, True)
                self.state = "idle"
                return self.state
            self._reanchor_armed = False
            self._jump_to_gaze(hx, hy, gaze_xy if self.gaze_jump else None, now, force_abs=self.gaze_jump)
            self._record_metrics(obs, ps, pinch, mid_pinch, True)
            self.state = "gaze_jump" if (self.gaze_jump and gaze_xy is not None) else "glide"
            return self.state

        if self._cur_px is None:
            self._cur_px = (self.screen_w * 0.5, self.screen_h * 0.5)
            self._cur_xy = (0.5, 0.5)

        snap_target = _extract_snap_target(snapped) if self.magnetic_snap else None

        # 3. Debounced Two-Finger Scroll (Peace pose held >= 5 consecutive frames)
        if obs.two_finger_scroll and not self._dragging and not self._pinch_down:
            self._scroll_streak += 1
            if self._scroll_streak >= 5:
                self.snap_locked = False
                self.snap_label = ""
                if self._prev_scroll_xy is None:
                    self._prev_scroll_xy = (hx, hy)
                else:
                    sdy = (hy - self._prev_scroll_xy[1]) / ps
                    sdx = (hx - self._prev_scroll_xy[0]) / ps
                    self._prev_scroll_xy = (hx, hy)
                    if abs(sdy) > 0.014:
                        self._scroll_acc_y += sdy * 1500.0 * self.sensitivity
                    if abs(sdx) > 0.028:
                        self._scroll_acc_x += sdx * 850.0 * self.sensitivity
                    v_emit = int(self._scroll_acc_y)
                    h_emit = int(self._scroll_acc_x)
                    if abs(v_emit) >= 15 or abs(h_emit) >= 24:
                        self._scroll_acc_y -= v_emit
                        self._scroll_acc_x -= h_emit
                        self.rel_mouse.scroll_hires(-v_emit, h_emit)
                self._prev_hand_xy = (hx, hy)
                self._prev_hand_ts = now
                self._record_metrics(obs, ps, pinch, mid_pinch, True)
                self.state = "scroll"
                return self.state
        else:
            self._scroll_streak = 0
            self._prev_scroll_xy = None
            self._scroll_acc_y = 0.0
            self._scroll_acc_x = 0.0

        # 4. Calibrated Index+Thumb Pinch -> Pre-Freeze -> Debounced Tap Click / Hold Drag
        pre_pinch_thresh = max(0.32, self.pinch_threshold - 0.28)
        release_thresh = max(0.26, self.pinch_threshold - 0.34)
        # Motion-guard: during rapid swipes, require a firmer pinch to prevent swipe-click misfires
        eff_press_thresh = min(0.92, self.pinch_threshold + (0.10 if box_speed > 1.8 else 0.0))

        if not self._pinch_down:
            if pinch < pre_pinch_thresh:
                self._pre_pinch_snapped = False
                self._pinch_streak = 0
            if pinch >= pre_pinch_thresh and not self._pre_pinch_snapped and snap_target is not None and self._cur_px is not None:
                tx, ty, tlbl = snap_target
                dist = math.hypot(tx - self._cur_px[0], ty - self._cur_px[1])
                if dist <= 36.0:
                    self._emit_rel_to(tx, ty)
                    self.snap_locked = True
                    self.snap_label = tlbl
                    self._pre_pinch_snapped = True
            if pinch >= eff_press_thresh:
                self._pinch_streak += 1
                if self._pinch_streak >= 2:
                    self._pinch_down = True
                    self._pinch_start_ts = now
                    self._pinch_streak = 0
                self._prev_hand_xy = (hx, hy)
                self._prev_hand_ts = now
                self._record_metrics(obs, ps, pinch, mid_pinch, True)
                self.state = "freeze"
                return self.state
            elif pinch >= pre_pinch_thresh:
                self._pinch_streak = 0
                self._prev_hand_xy = (hx, hy)
                self._prev_hand_ts = now
                self._record_metrics(obs, ps, pinch, mid_pinch, True)
                self.state = "freeze"
                return self.state
        else:
            if pinch <= release_thresh:
                self._pinch_down = False
                self._pre_pinch_snapped = False
                self._pinch_streak = 0
                self._prev_hand_xy = (hx, hy)
                self._prev_hand_ts = now
                if self._dragging:
                    self._release_drag()
                    self._record_metrics(obs, ps, pinch, mid_pinch, True)
                    self.state = "glide"
                    return self.state
                self.rel_mouse.click("left", 1)
                if self._cur_xy is not None:
                    self._last_click_xy = self._cur_xy
                self._flash_state = "click"
                self._flash_until = now + 0.32
                self._record_metrics(obs, ps, pinch, mid_pinch, True)
                self.state = "click"
                return self.state
            elif not self._dragging and (now - self._pinch_start_ts) >= 0.28:
                self.rel_mouse.set_left_button(True)
                self._dragging = True
            elif not self._dragging:
                self._prev_hand_xy = (hx, hy)
                self._prev_hand_ts = now
                self._record_metrics(obs, ps, pinch, mid_pinch, True)
                self.state = "freeze"
                return self.state

        # 6. Full-Screen Velocity-Adaptive Air Trackpad (Pure EV_REL, ZERO cage walls!)
        self._prev_hand_xy = (hx, hy)
        self._prev_hand_ts = now
        umag = math.hypot(ux, uy)
        if umag <= 0.0022:
            dx_px, dy_px = 0.0, 0.0
        else:
            # Soft deadzone subtraction avoids stutter at micro-movement threshold
            scale_d = (umag - 0.0022) / umag
            ux *= scale_d
            uy *= scale_d
            # Apple-trackpad sigmoid acceleration:
            #   slow micro-aim (speed ~ 0.1)  -> 0.52x sniper precision
            #   normal glide   (speed ~ 0.65) -> 1.15x full-screen comfort sweep
            #   brisk sweep    (speed >= 1.5) -> 1.95x effortless 49" edge-to-edge reach!
            accel = 0.48 + 1.47 / (1.0 + math.exp(-3.4 * (box_speed - 0.62)))
            dx_px = ux * float(self.screen_w) * accel * self.sensitivity
            dy_px = uy * float(self.screen_h) * accel * self.sensitivity

        # Optional soft AT-SPI magnetic aim-assist during slow fine-tuning
        self.snap_locked = False
        self.snap_label = ""
        if snap_target is not None and not self._dragging and self._cur_px is not None:
            tx, ty, tlbl = snap_target
            pred_x = max(0.0, min(float(self.screen_w), self._cur_px[0] + dx_px))
            pred_y = max(0.0, min(float(self.screen_h), self._cur_px[1] + dy_px))
            dist = math.hypot(tx - pred_x, ty - pred_y)
            if dist <= 42.0:
                self.snap_locked = True
                self.snap_label = tlbl
                if box_speed < 0.45:
                    dx_px += (tx - pred_x) * 0.22
                    dy_px += (ty - pred_y) * 0.22

        self._emit_rel_delta(dx_px, dy_px)
        self._record_metrics(obs, ps, pinch, mid_pinch, True)

        if self._dragging:
            self.state = "drag"
        elif self._flash_state and now < self._flash_until:
            self.state = self._flash_state
        else:
            self.state = "glide"
        return self.state
