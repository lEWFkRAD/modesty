"""Multimodal gaze+hand fusion engine with pre-blink rollback, keyboard rejection, and fixation stabilization."""
from __future__ import annotations

import collections
import math
import time
from dataclasses import dataclass, field
from typing import Any

import numpy as np

from .detectors import RawSightObservation
from .filters import GazeCalibrator, OneEuroFilter2D


@dataclass
class SightState:
    nx: float = 0.5
    ny: float = 0.5
    confidence: float = 0.0
    source: str = "none"
    gaze_nx: float | None = None
    gaze_ny: float | None = None
    gaze_conf: float = 0.0
    hand_nx: float | None = None
    hand_ny: float | None = None
    hand_conf: float = 0.0
    gesture: str = "idle"
    pinch_strength: float = 0.0
    calibrated: bool = False
    mode: str = "eyes_pinch"
    backend: str = "mediapipe-tasks"
    ts: float = 0.0
    last_gaze_feat: list[float] | None = field(default=None, repr=False)

    def to_payload(self) -> dict[str, Any]:
        return {
            "nx": round(self.nx, 4),
            "ny": round(self.ny, 4),
            "confidence": round(self.confidence, 3),
            "source": self.source,
            "gaze": {"nx": round(self.gaze_nx, 4), "ny": round(self.gaze_ny, 4), "conf": round(self.gaze_conf, 3)}
            if self.gaze_nx is not None and self.gaze_ny is not None
            else None,
            "hand": {"nx": round(self.hand_nx, 4), "ny": round(self.hand_ny, 4), "conf": round(self.hand_conf, 3)}
            if self.hand_nx is not None and self.hand_ny is not None
            else None,
            "gesture": self.gesture,
            "pinch_strength": round(self.pinch_strength, 3),
            "calibrated": self.calibrated,
            "mode": self.mode,
            "backend": self.backend,
            "ts": round(self.ts, 3),
        }


class SightFusionEngine:
    """Fuses calibrated Eye Gaze (agent attention + gaze zone) with Hand gestures."""

    def __init__(
        self,
        mode: str = "eyes_pinch",
        calibrator: GazeCalibrator | None = None,
        aux_calibrator: GazeCalibrator | None = None,
        screen_aspect: float = 16.0 / 9.0,
    ) -> None:
        self.mode = mode
        self.calibrator = calibrator or GazeCalibrator()
        self.aux_calibrator = aux_calibrator
        self.screen_aspect = max(1.0, float(screen_aspect))
        self._gaze_filter = OneEuroFilter2D(min_cutoff=0.55, beta=0.14)
        self._hand_filter = OneEuroFilter2D(min_cutoff=0.85, beta=0.07)
        self._fixation_xy: tuple[float, float] | None = None
        self.last_saccade_ts: float = 0.0
        self._recent_gaze_feats: collections.deque[tuple[float, list[float]]] = collections.deque(maxlen=90)
        self._recent_aux_gaze_feats: collections.deque[tuple[float, list[float]]] = collections.deque(maxlen=90)
        self.face_cam0: bool = False
        self.face_cam1: bool = False
        self._last_valid_gaze_ts: float = 0.0
        self._blink_until: float = 0.0
        self._pre_blink_hist: collections.deque[tuple[float, float, float]] = collections.deque(maxlen=10)
        self._in_blink: bool = False
        self._blink_start_ts: float = 0.0
        self._last_blink_ts: float = 0.0
        self._last_blink_xy: tuple[float, float] | None = None
        self._last_double_blink_ts: float = 0.0
        self._pinching = False
        self._pinch_frozen_xy: tuple[float, float] | None = None
        self._prev_hand_raw: tuple[float, float] | None = None
        self._prev_gaze_anchor: tuple[float, float] | None = None
        self._cursor_x: float = 0.5
        self._cursor_y: float = 0.5
        self._palm_frames = 0
        self._last_click_ts = 0.0
        self._last_stop_ts = 0.0
        self.state = SightState(mode=mode, calibrated=self.calibrator.calibrated)

    def get_averaged_gaze_feat(self, max_age_s: float = 0.35) -> list[float] | None:
        now = time.monotonic()
        recent = [f for ts, f in self._recent_gaze_feats if (now - ts) <= max_age_s]
        if not recent:
            return self.state.last_gaze_feat
        arr = np.median(np.asarray(recent, dtype=np.float64), axis=0)
        return [float(v) for v in arr]

    def get_averaged_aux_gaze_feat(self, max_age_s: float = 0.35) -> list[float] | None:
        now = time.monotonic()
        recent = [f for ts, f in self._recent_aux_gaze_feats if (now - ts) <= max_age_s]
        if not recent:
            return None
        arr = np.median(np.asarray(recent, dtype=np.float64), axis=0)
        return [float(v) for v in arr]

    def update(self, obs: RawSightObservation, aux_obs: RawSightObservation | None = None) -> SightState:
        now = obs.ts or time.monotonic()
        st = SightState(
            ts=now,
            mode=self.mode,
            backend=obs.backend,
            calibrated=self.calibrator.calibrated or bool(self.aux_calibrator and self.aux_calibrator.calibrated),
            gaze_conf=obs.gaze_conf,
            hand_conf=obs.hand_conf,
            pinch_strength=obs.pinch_strength,
            last_gaze_feat=obs.gaze_feat,
        )

        # 1. Pre-Blink Rollback + Wide Blink Freeze + Double-Blink Detection
        blink_max = max(float(obs.blink_score), float(aux_obs.blink_score) if aux_obs is not None else 0.0)
        double_blink_xy: tuple[float, float] | None = None
        if blink_max > 0.30:
            if not self._in_blink:
                self._in_blink = True
                self._blink_start_ts = now
                pre_xy = self._fixation_xy
                for ts_h, hx_h, hy_h in self._pre_blink_hist:
                    if (now - ts_h) >= 0.08:
                        pre_xy = (hx_h, hy_h)
                        break
                if pre_xy is not None:
                    self._fixation_xy = pre_xy
                if (
                    self._last_blink_ts > 0.0
                    and 0.14 <= (now - self._last_blink_ts) <= 0.75
                    and (now - self._last_double_blink_ts) >= 0.95
                    and self._last_blink_xy is not None
                ):
                    double_blink_xy = self._last_blink_xy
                    self._last_double_blink_ts = now
                    self._last_blink_ts = 0.0
                else:
                    self._last_blink_ts = now
                    self._last_blink_xy = pre_xy
            self._blink_until = now + 0.15
        elif blink_max < 0.22:
            if self._in_blink:
                if (now - self._blink_start_ts) > 0.55:
                    self._last_blink_ts = 0.0
                self._in_blink = False
        blinking = self._in_blink or (now < self._blink_until)

        # 2. Gaze Prediction with Look-Away & Keyboard-Glance Rejection
        gaze_preds: list[tuple[float, float, float]] = []
        self.face_cam0 = bool(obs.gaze_feat is not None and obs.gaze_conf > 0.2)
        self.face_cam1 = bool(aux_obs is not None and aux_obs.gaze_feat is not None and aux_obs.gaze_conf > 0.2)
        if self.face_cam0 and obs.gaze_feat is not None:
            yaw0 = float(obs.gaze_feat[2]) if len(obs.gaze_feat) > 2 else 0.0
            pitch0 = float(obs.gaze_feat[3]) if len(obs.gaze_feat) > 3 else 0.0
            if abs(yaw0) <= 0.92 and abs(pitch0) <= 0.72:
                if not blinking:
                    self._recent_gaze_feats.append((now, obs.gaze_feat))
                px0, py0 = self.calibrator.predict_raw(obs.gaze_feat)
                w0 = obs.gaze_conf * max(0.05, math.cos(max(-1.35, min(1.35, yaw0))) ** 4)
                if self.calibrator.calibrated:
                    w0 *= 5.0
                gaze_preds.append((px0, py0, w0))

        if self.face_cam1 and aux_obs is not None and aux_obs.gaze_feat is not None:
            yaw1 = float(aux_obs.gaze_feat[2]) if len(aux_obs.gaze_feat) > 2 else 0.0
            pitch1 = float(aux_obs.gaze_feat[3]) if len(aux_obs.gaze_feat) > 3 else 0.0
            if abs(yaw1) <= 0.92 and abs(pitch1) <= 0.72:
                if not blinking:
                    self._recent_aux_gaze_feats.append((now, aux_obs.gaze_feat))
                cal1 = self.aux_calibrator or self.calibrator
                px1, py1 = cal1.predict_raw(aux_obs.gaze_feat)
                w1 = aux_obs.gaze_conf * max(0.05, math.cos(max(-1.35, min(1.35, yaw1))) ** 4)
                if cal1.calibrated:
                    w1 *= 5.0
                gaze_preds.append((px1, py1, w1))
                st.gaze_conf = max(st.gaze_conf, aux_obs.gaze_conf)

        if gaze_preds and not blinking:
            w_tot = sum(w for _, _, w in gaze_preds)
            raw_gx = sum(x * w for x, _, w in gaze_preds) / max(1e-6, w_tot)
            raw_gy = sum(y * w for _, y, w in gaze_preds) / max(1e-6, w_tot)
            looking_at_keyboard = (raw_gy > 1.10) or (raw_gx < -0.18) or (raw_gx > 1.18) or (raw_gy < -0.18)
            if looking_at_keyboard:
                st.gaze_conf = 0.0
            else:
                if self._last_valid_gaze_ts > 0.0 and (now - self._last_valid_gaze_ts) > 0.35:
                    self._gaze_filter.reset()
                    self._fixation_xy = None
                self._last_valid_gaze_ts = now
                clamped_x = max(0.0, min(1.0, raw_gx))
                clamped_y = max(0.0, min(1.0, raw_gy))
                # Instant Saccade Snap: when eyes jump across the monitor (>0.065 norm),
                # reset the One-Euro filter so gaze lands in 1 frame (~16-30ms) instead of
                # lagging 300ms behind when you glance at the 3D mouse or another window!
                if self._fixation_xy is not None:
                    raw_jump = math.hypot(
                        (clamped_x - self._fixation_xy[0]) / 0.065,
                        (clamped_y - self._fixation_xy[1]) / 0.085,
                    )
                    if raw_jump >= 1.0:
                        self._gaze_filter.reset()
                        self._fixation_xy = (clamped_x, clamped_y)
                        self.last_saccade_ts = now
                gx, gy = self._gaze_filter.filter(clamped_x, clamped_y, now)
                gx, gy = max(0.0, min(1.0, gx)), max(0.0, min(1.0, gy))
                if self._fixation_xy is None:
                    self._fixation_xy = (gx, gy)
                else:
                    dx = gx - self._fixation_xy[0]
                    dy = gy - self._fixation_xy[1]
                    dist = math.hypot(dx / 0.020, dy / 0.032)
                    alpha = 0.08 if dist < 1.0 else (0.35 if dist < 2.0 else 1.0)
                    self._fixation_xy = (
                        self._fixation_xy[0] + dx * alpha,
                        self._fixation_xy[1] + dy * alpha,
                    )
                self._pre_blink_hist.append((now, self._fixation_xy[0], self._fixation_xy[1]))
                st.gaze_nx, st.gaze_ny = self._fixation_xy
        elif blinking and self._fixation_xy is not None:
            st.gaze_nx, st.gaze_ny = self._fixation_xy
            st.gaze_conf = max(st.gaze_conf, 0.85)
        else:
            st.gaze_conf = 0.0

        # 3. Hand delta & gesture telemetry
        hand_dx, hand_dy = 0.0, 0.0
        has_hand = obs.hand_nx is not None and obs.hand_ny is not None and obs.hand_conf > 0.35
        if has_hand:
            hx, hy = self._hand_filter.filter(obs.hand_nx, obs.hand_ny, now)  # type: ignore[arg-type]
            st.hand_nx, st.hand_ny = max(0.0, min(1.0, hx)), max(0.0, min(1.0, hy))
            if self._prev_hand_raw is not None:
                rx = hx - self._prev_hand_raw[0]
                ry = hy - self._prev_hand_raw[1]
                speed = math.hypot(rx, ry)
                if speed > 0.0022:
                    gain_y = 2.0 + min(3.0, speed * 52.0)
                    aspect_scale = (16.0 / 9.0) / max(1.0, self.screen_aspect)
                    gain_x = gain_y * max(0.35, min(1.2, aspect_scale))
                    hand_dx, hand_dy = rx * gain_x, ry * gain_y
            self._prev_hand_raw = (hx, hy)
        else:
            self._prev_hand_raw = None

        if obs.open_palm:
            self._palm_frames += 1
            self._pinch_frozen_xy = None
            if self._palm_frames >= 6 and (now - self._last_stop_ts) > 1.0:
                st.gesture = "open_palm_stop"
                self._last_stop_ts = now
            else:
                st.gesture = "open_palm"
        else:
            self._palm_frames = 0
            if obs.pinch_strength >= 0.48 and self._pinch_frozen_xy is None:
                self._pinch_frozen_xy = (self._cursor_x, self._cursor_y)
            elif obs.pinch_strength < 0.35:
                self._pinch_frozen_xy = None

            if not self._pinching and obs.pinch_strength >= 0.72:
                self._pinching = True
                if (now - self._last_click_ts) > 0.35:
                    st.gesture = "pinch_click"
                    self._last_click_ts = now
                else:
                    st.gesture = "pinch_hold"
            elif self._pinching:
                if obs.pinch_strength <= 0.42:
                    self._pinching = False
                    st.gesture = "point" if obs.pointing else "idle"
                else:
                    st.gesture = "pinch_hold"
            elif obs.pointing:
                st.gesture = "point"
            else:
                st.gesture = "idle"

        has_gaze = st.gaze_nx is not None and st.gaze_ny is not None
        if self._pinch_frozen_xy is not None:
            st.nx, st.ny = self._pinch_frozen_xy
            st.confidence = max(st.gaze_conf, st.hand_conf, 0.85)
            st.source = self.state.source if self.state.source != "none" else ("hand" if has_hand else "gaze")
        elif self.mode == "hand_ray" and has_hand:
            self._cursor_x = max(0.0, min(1.0, self._cursor_x + hand_dx))
            self._cursor_y = max(0.0, min(1.0, self._cursor_y + hand_dy))
            st.nx, st.ny, st.confidence, st.source = self._cursor_x, self._cursor_y, st.hand_conf, "hand"
        elif self.mode == "fused" and has_gaze and has_hand:
            if self._prev_gaze_anchor is None:
                self._prev_gaze_anchor = (st.gaze_nx, st.gaze_ny)  # type: ignore[assignment]
                self._cursor_x, self._cursor_y = st.gaze_nx, st.gaze_ny  # type: ignore[assignment]
            else:
                gaze_jump = math.hypot(st.gaze_nx - self._prev_gaze_anchor[0], st.gaze_ny - self._prev_gaze_anchor[1])  # type: ignore[operator]
                if gaze_jump > 0.14:
                    self._cursor_x, self._cursor_y = st.gaze_nx, st.gaze_ny  # type: ignore[assignment]
                    self._prev_gaze_anchor = (st.gaze_nx, st.gaze_ny)  # type: ignore[assignment]
                else:
                    self._cursor_x = max(0.0, min(1.0, self._cursor_x + hand_dx))
                    self._cursor_y = max(0.0, min(1.0, self._cursor_y + hand_dy))
            st.nx, st.ny, st.confidence, st.source = self._cursor_x, self._cursor_y, max(st.hand_conf, st.gaze_conf), "fused"
        elif has_gaze:
            self._cursor_x, self._cursor_y = st.gaze_nx, st.gaze_ny  # type: ignore[assignment]
            self._prev_gaze_anchor = (st.gaze_nx, st.gaze_ny)  # type: ignore[assignment]
            st.nx, st.ny, st.confidence, st.source = self._cursor_x, self._cursor_y, st.gaze_conf, "gaze"
        elif has_hand:
            self._cursor_x = max(0.0, min(1.0, self._cursor_x + hand_dx))
            self._cursor_y = max(0.0, min(1.0, self._cursor_y + hand_dy))
            st.nx, st.ny, st.confidence, st.source = self._cursor_x, self._cursor_y, st.hand_conf, "hand"
        else:
            st.nx, st.ny, st.confidence, st.source = self._cursor_x, self._cursor_y, 0.0, "none"

        if double_blink_xy is not None:
            st.gesture = "double_blink"
            st.nx, st.ny = double_blink_xy
            st.confidence = max(st.confidence, 0.92)
            st.source = "gaze"

        self.state = st
        return st
