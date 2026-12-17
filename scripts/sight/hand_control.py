"""Gaze-Bounded 1:1 Hand Fine-Tuner ('Eyes Set the Bounds, Hand Picks the Target').

Hybrid Wayland control:
  1. One-shot EV_ABS Gaze-Zone Jump (`UinputAbsolutePointer`) on hand-raise or Fist re-aim.
  2. Pure EV_REL micro-precision fine-tuning, clicks, drags, and hi-res scroll (`UinputRelativeMouse`).
  3. Optional AT-SPI Magnetic Aim-Assist: gentle pull during slow fine-tuning + clean pre-pinch snap.
"""
from __future__ import annotations

import math
from typing import Any

from .detectors import RawSightObservation
from .filters import OneEuroFilter2D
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
    """Maps hand motion 1:1 inside a Gaze-anchored Focus Zone using pure EV_REL Wayland deltas.

    - Eyes set the horizontal Focus Zone (+/-720px) & vertical anchor (0.28..0.72) via a 1-shot
      EV_ABS Gaze-Zone Jump when you raise your hand or close/open a Fist at a new window.
    - Hand sweeps full vertical 0..screen_h height and +/-720px horizontally via pure EV_REL
      relative steps (zero absolute-tablet jitter), with optional AT-SPI magnetic aim-assist,
      pre-pinch aim lock, tap click, hold drag, middle-pinch right-click, and 2-finger scroll.
    """

    STATES = HAND_STATE_NAMES

    def __init__(
        self,
        abs_ptr: UinputAbsolutePointer,
        rel_mouse: UinputRelativeMouse,
        *,
        screen_w: int = 4096,
        screen_h: int = 1152,
        zone_half_w_px: float = 720.0,
        zone_half_h_px: float = 720.0,
        enabled: bool = True,
        gaze_jump: bool = True,
        sensitivity: float = 1.0,
        pinch_threshold: float = 0.70,
        magnetic_snap: bool = True,
    ) -> None:
        self.abs_ptr = abs_ptr
        self.rel_mouse = rel_mouse
        self.screen_w = max(640, int(screen_w))
        self.screen_h = max(480, int(screen_h))
        self.zone_half_w_px = float(zone_half_w_px)
        self.zone_half_h_px = float(zone_half_h_px)
        self.enabled = bool(enabled)
        self.gaze_jump = bool(gaze_jump)
        self.sensitivity = max(0.35, min(2.5, float(sensitivity)))
        self.pinch_threshold = max(0.45, min(0.92, float(pinch_threshold)))
        self.magnetic_snap = bool(magnetic_snap)

        self._filter = OneEuroFilter2D(min_cutoff=1.35, beta=0.14)
        self._zone_center_px: tuple[float, float] | None = None
        self._hand_origin: tuple[float, float] | None = None
        self._origin_palm_scale: float = 0.14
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
        self._fist_was_down = False
        self._flash_state: str | None = None
        self._flash_until = 0.0

        self._pinch_down = False
        self._pinch_start_ts = 0.0
        self._pre_pinch_snapped = False
        self._dragging = False
        self._mid_pinch_down = False
        self._last_rclick_ts = 0.0
        self._scroll_frames = 0

        self.snap_locked: bool = False
        self.snap_label: str = ""
        self._last_metrics: dict[str, Any] = {
            "pinch": 0.0,
            "mid_pinch": 0.0,
            "palm_scale": 0.14,
            "fist": False,
            "scroll": False,
            "snap_locked": False,
            "snap_label": "",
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
        self._zone_center_px = None
        self._hand_origin = None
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
        self._mid_pinch_down = False
        self._scroll_frames = 0
        self._fist_was_down = False
        self._hand_seen_frames = 0
        self._reanchor_armed = True
        self.snap_locked = False
        self.snap_label = ""

    def _emit_rel_to(self, target_px: float, target_py: float) -> None:
        """Emit pure EV_REL delta from virtual cursor `_cur_px` to `(target_px, target_py)`."""
        target_px = max(0.0, min(float(self.screen_w), float(target_px)))
        target_py = max(0.0, min(float(self.screen_h), float(target_py)))
        if self._cur_px is None:
            self._cur_px = (target_px, target_py)
            self._cur_xy = (target_px / float(self.screen_w), target_py / float(self.screen_h))
            return
        step_x = (target_px - self._cur_px[0]) + self._rel_rem_x
        step_y = (target_py - self._cur_px[1]) + self._rel_rem_y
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

    def _anchor_zone(self, hx: float, hy: float, palm_scale: float, gaze_xy: tuple[float, float] | None, now: float) -> None:
        if gaze_xy is not None:
            cx = max(0.0, min(1.0, float(gaze_xy[0]))) * self.screen_w
            cy = max(0.28, min(0.72, float(gaze_xy[1]))) * self.screen_h
        elif self._cur_px is not None:
            cx = self._cur_px[0]
            cy = max(0.28, min(0.72, self._cur_px[1] / float(self.screen_h))) * self.screen_h
        else:
            cx = self.screen_w * 0.5
            cy = self.screen_h * 0.5
        self._zone_center_px = (cx, cy)
        self._hand_origin = (hx, hy)
        self._origin_palm_scale = max(0.055, min(0.38, float(palm_scale or 0.14)))
        self._cur_px = (cx, cy)
        self._rel_rem_x = 0.0
        self._rel_rem_y = 0.0
        self._prev_hand_xy = (hx, hy)
        self._prev_hand_ts = now
        self._pre_pinch_snapped = False
        self.snap_locked = False
        self.snap_label = ""
        nx = max(0.0, min(1.0, cx / float(self.screen_w)))
        ny = max(0.0, min(1.0, cy / float(self.screen_h)))
        self._cur_xy = (nx, ny)
        # 1-shot absolute Gaze-Zone Jump; all subsequent fine-tuning uses pure EV_REL!
        self.abs_ptr.move(nx, ny, deadzone=0.0)
        self._flash_state = "gaze_jump"
        self._flash_until = now + 0.35

    def _record_metrics(self, obs: RawSightObservation, ps: float) -> None:
        self._last_metrics = {
            "pinch": round(float(obs.pinch_strength), 3),
            "mid_pinch": round(float(obs.mid_pinch_strength), 3),
            "palm_scale": round(float(ps), 3),
            "fist": bool(obs.fist_clutch),
            "scroll": bool(obs.two_finger_scroll),
            "snap_locked": bool(self.snap_locked),
            "snap_label": self.snap_label,
        }

    def update(
        self,
        obs: RawSightObservation,
        gaze_xy: tuple[float, float] | None,
        now: float,
        *,
        physical_mouse_active: bool = False,
        snapped: dict[str, Any] | None = None,
    ) -> str:
        if not self.enabled:
            self._release_drag()
            self.snap_locked = False
            self.snap_label = ""
            self.state = "off"
            return self.state

        if physical_mouse_active:
            self._release_drag()
            self._reanchor_armed = True
            self.snap_locked = False
            self.snap_label = ""
            self.state = "idle"
            return self.state

        has_hand = obs.hand_nx is not None and obs.hand_ny is not None and obs.hand_conf > 0.35
        if not has_hand:
            absent_s = (now - self._last_hand_ts) if self._last_hand_ts > 0.0 else 99.0
            if absent_s > 0.24:
                self._release_drag()
                self._pinch_down = False
                self._pre_pinch_snapped = False
                self._mid_pinch_down = False
                self._scroll_frames = 0
                self._fist_was_down = False
                self._hand_seen_frames = 0
            if absent_s > 0.55:
                self._reanchor_armed = True
                self._hand_origin = None
            self.snap_locked = False
            self.snap_label = ""
            self.state = "idle"
            return self.state

        self._last_hand_ts = now
        self._hand_seen_frames += 1

        hx, hy = self._filter.filter(float(obs.hand_nx), float(obs.hand_ny), now)  # type: ignore[arg-type]
        ps = max(0.055, min(0.38, float(obs.palm_scale or 0.14)))
        if self._prev_hand_xy is not None and now > self._prev_hand_ts:
            dt = max(0.008, min(0.25, now - self._prev_hand_ts))
            hand_speed = math.hypot(hx - self._prev_hand_xy[0], hy - self._prev_hand_xy[1]) / (dt * ps)
        else:
            hand_speed = 0.0
        self._prev_hand_xy = (hx, hy)
        self._prev_hand_ts = now

        # 1. Fist = Re-Aim Clutch (close while looking at new window, open to jump Gaze Zone!)
        if obs.fist_clutch and not self._dragging:
            self._fist_was_down = True
            self._scroll_frames = 0
            self.snap_locked = False
            self.snap_label = ""
            self._record_metrics(obs, ps)
            self.state = "clutch"
            return self.state

        if self._fist_was_down:
            self._fist_was_down = False
            self._anchor_zone(hx, hy, ps, gaze_xy if self.gaze_jump else None, now)
            self._record_metrics(obs, ps)
            self.state = "gaze_jump"
            return self.state

        # 2. Fresh hand raise -> 1-shot Gaze-Zone Jump
        if self._reanchor_armed:
            if self._hand_seen_frames < 3:
                self._record_metrics(obs, ps)
                self.state = "glide"
                return self.state
            self._reanchor_armed = False
            self._anchor_zone(hx, hy, ps, gaze_xy if self.gaze_jump else None, now)
            self._record_metrics(obs, ps)
            self.state = "gaze_jump"
            return self.state

        if self._zone_center_px is None or self._hand_origin is None or self._cur_px is None:
            self._anchor_zone(hx, hy, ps, gaze_xy if self.gaze_jump else None, now)

        snap_target = _extract_snap_target(snapped) if self.magnetic_snap else None

        # 3. Two-Finger Scroll (Peace pose)
        if obs.two_finger_scroll and not self._dragging and not self._pinch_down:
            self._scroll_frames += 1
            self.snap_locked = False
            self.snap_label = ""
            if self._prev_scroll_xy is None:
                self._prev_scroll_xy = (hx, hy)
            else:
                sdy = (hy - self._prev_scroll_xy[1]) / ps
                sdx = (hx - self._prev_scroll_xy[0]) / ps
                self._prev_scroll_xy = (hx, hy)
                if self._scroll_frames >= 2:
                    if abs(sdy) > 0.012:
                        self._scroll_acc_y += sdy * 1550.0 * self.sensitivity
                    if abs(sdx) > 0.025:
                        self._scroll_acc_x += sdx * 900.0 * self.sensitivity
                    v_emit = int(self._scroll_acc_y)
                    h_emit = int(self._scroll_acc_x)
                    if abs(v_emit) >= 15 or abs(h_emit) >= 24:
                        self._scroll_acc_y -= v_emit
                        self._scroll_acc_x -= h_emit
                        self.rel_mouse.scroll_hires(-v_emit, h_emit)
            self._record_metrics(obs, ps)
            self.state = "scroll"
            return self.state
        else:
            self._scroll_frames = 0
            self._prev_scroll_xy = None
            self._scroll_acc_y = 0.0
            self._scroll_acc_x = 0.0

        # 4. Middle+Thumb Pinch -> Right Click (pure EV_REL mouse button)
        if obs.mid_pinch_strength >= 0.45 and obs.pinch_strength < 0.45 and not self._dragging:
            if obs.mid_pinch_strength >= 0.74 and not self._mid_pinch_down and (now - self._last_rclick_ts) >= 0.45:
                self._mid_pinch_down = True
                self._last_rclick_ts = now
                self.rel_mouse.click("right", 1)
                self._flash_state = "right_click"
                self._flash_until = now + 0.35
                self._record_metrics(obs, ps)
                self.state = "right_click"
                return self.state
            self._record_metrics(obs, ps)
            self.state = "freeze"
            return self.state
        elif obs.mid_pinch_strength <= 0.35:
            self._mid_pinch_down = False

        # 5. Index+Thumb Pinch -> Optional Pre-Pinch Magnetic Snap -> Aim Lock -> Click / Hold Drag
        pre_pinch_thresh = max(0.32, self.pinch_threshold - 0.28)
        release_thresh = max(0.28, self.pinch_threshold - 0.30)
        if not self._pinch_down:
            if obs.pinch_strength < pre_pinch_thresh:
                self._pre_pinch_snapped = False
            if obs.pinch_strength >= pre_pinch_thresh and not self._pre_pinch_snapped and snap_target is not None and self._cur_px is not None:
                tx, ty, tlbl = snap_target
                dist = math.hypot(tx - self._cur_px[0], ty - self._cur_px[1])
                if dist <= 36.0:
                    self._emit_rel_to(tx, ty)
                    self.snap_locked = True
                    self.snap_label = tlbl
                    self._pre_pinch_snapped = True
            if obs.pinch_strength >= self.pinch_threshold:
                self._pinch_down = True
                self._pinch_start_ts = now
                self._record_metrics(obs, ps)
                self.state = "freeze"
                return self.state
            elif obs.pinch_strength >= pre_pinch_thresh:
                self._record_metrics(obs, ps)
                self.state = "freeze"
                return self.state
        else:
            if obs.pinch_strength <= release_thresh:
                self._pinch_down = False
                self._pre_pinch_snapped = False
                if self._dragging:
                    self._release_drag()
                    self._record_metrics(obs, ps)
                    self.state = "glide"
                    return self.state
                self.rel_mouse.click("left", 1)
                self._flash_state = "click"
                self._flash_until = now + 0.32
                self._record_metrics(obs, ps)
                self.state = "click"
                return self.state
            elif not self._dragging and (now - self._pinch_start_ts) >= 0.24:
                self.rel_mouse.set_left_button(True)
                self._dragging = True
            elif not self._dragging:
                self._record_metrics(obs, ps)
                self.state = "freeze"
                return self.state

        # 6. 1:1 Linear Gaze-Zone Target + Pure EV_REL Fine-Tuning + Soft AT-SPI Aim-Assist
        assert self._zone_center_px is not None and self._hand_origin is not None
        off_x = (hx - self._hand_origin[0]) / self._origin_palm_scale
        off_y = (hy - self._hand_origin[1]) / self._origin_palm_scale
        off_mag = math.hypot(off_x, off_y)
        if off_mag <= 0.03:
            off_x, off_y = 0.0, 0.0
        else:
            scale_d = (off_mag - 0.03) / off_mag
            off_x *= scale_d
            off_y *= scale_d

        dx_px = max(-self.zone_half_w_px, min(self.zone_half_w_px, off_x * 540.0 * self.sensitivity))
        dy_px = max(-self.zone_half_h_px, min(self.zone_half_h_px, off_y * 620.0 * self.sensitivity))
        target_px = max(0.0, min(float(self.screen_w), self._zone_center_px[0] + dx_px))
        target_py = max(0.0, min(float(self.screen_h), self._zone_center_px[1] + dy_px))

        self.snap_locked = False
        self.snap_label = ""
        if snap_target is not None and not self._dragging:
            tx, ty, tlbl = snap_target
            dist = math.hypot(tx - target_px, ty - target_py)
            if dist <= 42.0:
                self.snap_locked = True
                self.snap_label = tlbl
                if hand_speed < 0.85:
                    target_px += (tx - target_px) * 0.22
                    target_py += (ty - target_py) * 0.22

        self._emit_rel_to(target_px, target_py)
        self._record_metrics(obs, ps)

        if self._dragging:
            self.state = "drag"
        elif self._flash_state and now < self._flash_until:
            self.state = self._flash_state
        else:
            self.state = "glide"
        return self.state
