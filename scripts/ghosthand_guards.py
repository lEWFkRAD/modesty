#!/usr/bin/env python3
"""Deterministic reliability guards for Ghosthand (ported from NVIDIA NOCA).

Provides two opt-in, zero-overhead admission gates for `cua_observe` / `cua_do`:
  1. `ObservationStateStore`: issues short-lived `state_id` tokens bound to
     workspace, target/active window identity, and a compact 64x36 grayscale
     frame signature. Rejects stale/expired actions before any input is sent.
  2. `BoundedIdempotencyStore`: thread-safe reserve/join/replay store keyed by
     `idempotency_key` + canonical request hash so retries after timeouts never
     double-click or double-submit mutations.

And one gate that is always on, `ActionScope`: ends a request's clicks and typing when someone asks
for a stop or when the program that sent the request hangs up.
"""
from __future__ import annotations

import copy
import hashlib
import json
import secrets
import threading
import time
from collections import OrderedDict
from dataclasses import dataclass
from typing import Any, Callable

try:
    import numpy as np
except Exception:  # pragma: no cover - numpy is always installed on host
    np = None  # type: ignore[assignment]


class InputStopped(RuntimeError):
    """The rest of a request's input must not be sent."""


class ActionScope:
    """What one request may still do on the screen."""

    def __init__(
        self,
        stop_seq: Callable[[], int],
        caller_gone: Callable[[], bool] | None = None,
        *,
        must_name_window: bool = False,
    ) -> None:
        self._stop_seq = stop_seq
        self._started_at = stop_seq()
        self._caller_gone = caller_gone
        # An agent's action can wait for an approval, and the window in front may be another one by then.
        self.must_name_window = must_name_window
        self.window: dict[str, Any] | None = None  # the one this request brought to the front

    def check(self, _ch: str = "") -> None:
        """Raises once nothing more may be sent. Typing passes the next character, which does not matter here."""
        if self._stop_seq() != self._started_at:
            raise InputStopped("the user stopped Ghosthand. Do not try again unless they ask for it")
        if self._caller_gone is not None and self._caller_gone():
            raise InputStopped("the program that asked for this hung up")


def _frame_thumb(bgr: Any, target_w: int = 64, target_h: int = 36) -> Any:
    """Compute a fast ~0.05 ms 64x36 float32 luma thumbnail from a BGR ndarray."""
    if bgr is None or np is None:
        return None
    if not hasattr(bgr, "shape") or len(bgr.shape) < 2:
        return None
    h, w = int(bgr.shape[0]), int(bgr.shape[1])
    if h <= 0 or w <= 0:
        return None
    sy = max(1, h // target_h)
    sx = max(1, w // target_w)
    sub = bgr[::sy, ::sx]
    if sub.ndim == 3 and sub.shape[2] >= 3:
        # Fast integer-friendly luma approximation over BGR channels
        gray = (
            0.114 * sub[:, :, 0].astype(np.float32)
            + 0.587 * sub[:, :, 1].astype(np.float32)
            + 0.299 * sub[:, :, 2].astype(np.float32)
        )
    else:
        gray = sub.astype(np.float32)
    return gray[:target_h, :target_w]


def _active_window_signature(
    windows: list[dict[str, Any]] | None,
    target_win: dict[str, Any] | None = None,
) -> tuple[tuple[int | None, str] | None, tuple[tuple[int | None, str], ...]]:
    """Extract deterministic window identity tuples for stale-state checks."""
    wins = windows or []
    target_sig: tuple[int | None, str] | None = None
    if isinstance(target_win, dict):
        pid = int(target_win["pid"]) if target_win.get("pid") is not None else None
        title = str(target_win.get("title") or target_win.get("name") or "")
        target_sig = (pid, title)

    focused_sig: list[tuple[int | None, str]] = []
    for w in wins:
        if not isinstance(w, dict):
            continue
        pid = int(w["pid"]) if w.get("pid") is not None else None
        title = str(w.get("title") or w.get("name") or "")
        if w.get("active") or w.get("focused"):
            focused_sig.insert(0, (pid, title))
        else:
            focused_sig.append((pid, title))
    return target_sig, tuple(focused_sig[:8])


@dataclass(frozen=True)
class ObservationRecord:
    state_id: str
    workspace: str
    created_at: float
    expires_at: float
    target_sig: tuple[int | None, str] | None
    window_sigs: tuple[tuple[int | None, str], ...]
    frame_thumb: Any


class ObservationStateStore:
    """Bounded, thread-safe `state_id` registry with stale/expired rejection."""

    def __init__(
        self,
        *,
        max_entries: int = 64,
        default_ttl_s: float = 30.0,
        clock: Callable[[], float] = time.monotonic,
    ) -> None:
        self._max_entries = max(4, int(max_entries))
        self._default_ttl_s = max(1.0, float(default_ttl_s))
        self._clock = clock
        self._lock = threading.RLock()
        self._records: OrderedDict[str, ObservationRecord] = OrderedDict()
        self._rejected_stale = 0
        self._rejected_expired = 0

    def _prune_locked(self, now: float) -> None:
        expired = [k for k, r in self._records.items() if r.expires_at <= now]
        for k in expired:
            self._records.pop(k, None)
        while len(self._records) > self._max_entries:
            self._records.popitem(last=False)

    def mint(
        self,
        *,
        workspace: str,
        windows: list[dict[str, Any]] | None = None,
        bgr: Any = None,
        target_win: dict[str, Any] | None = None,
        ttl_s: float | None = None,
    ) -> str:
        now = self._clock()
        ttl = self._default_ttl_s if ttl_s is None else max(0.5, float(ttl_s))
        sid = f"ghs_{secrets.token_hex(6)}"
        target_sig, win_sigs = _active_window_signature(windows, target_win)
        rec = ObservationRecord(
            state_id=sid,
            workspace=str(workspace or "ghost").lower(),
            created_at=now,
            expires_at=now + ttl,
            target_sig=target_sig,
            window_sigs=win_sigs,
            frame_thumb=_frame_thumb(bgr),
        )
        with self._lock:
            self._prune_locked(now)
            self._records[sid] = rec
            if len(self._records) > self._max_entries:
                self._records.popitem(last=False)
        return sid

    def verify(
        self,
        state_id: str,
        *,
        workspace: str,
        current_windows: list[dict[str, Any]] | None = None,
        current_bgr: Any = None,
        max_visual_drift: float = 0.06,
    ) -> dict[str, Any]:
        sid = str(state_id or "").strip()
        ws = str(workspace or "ghost").lower()
        now = self._clock()
        with self._lock:
            rec = self._records.get(sid)
            if rec is None:
                return {
                    "ok": False,
                    "error_code": "state_not_found",
                    "reason": f"unknown or evicted state_id '{sid}'",
                    "hint": "Call cua_observe to acquire a fresh state_id before retrying.",
                }
            age_ms = round((now - rec.created_at) * 1000.0, 1)
            if now >= rec.expires_at:
                self._records.pop(sid, None)
                self._rejected_expired += 1
                return {
                    "ok": False,
                    "error_code": "state_expired",
                    "reason": f"state_id '{sid}' expired (age={age_ms}ms)",
                    "age_ms": age_ms,
                    "hint": "Call cua_observe to acquire a fresh state_id before retrying.",
                }

        if rec.workspace != ws:
            return {
                "ok": False,
                "error_code": "state_workspace_mismatch",
                "reason": f"state_id '{sid}' belongs to workspace '{rec.workspace}', not '{ws}'",
                "hint": "Pass a state_id observed on the same workspace.",
            }

        _, cur_sigs = _active_window_signature(current_windows, None)
        if rec.target_sig is not None:
            cur_pids = {sig[0] for sig in cur_sigs if sig[0] is not None}
            if rec.target_sig[0] is not None and cur_pids and rec.target_sig[0] not in cur_pids:
                with self._lock:
                    self._rejected_stale += 1
                return {
                    "ok": False,
                    "error_code": "state_stale",
                    "reason": "target_window_gone",
                    "observed_target": {"pid": rec.target_sig[0], "title": rec.target_sig[1]},
                    "age_ms": age_ms,
                    "hint": "Target window closed or changed; call cua_observe to refresh state_id.",
                }
        elif rec.window_sigs and cur_sigs and rec.window_sigs[0] != cur_sigs[0]:
            with self._lock:
                self._rejected_stale += 1
            return {
                "ok": False,
                "error_code": "state_stale",
                "reason": "active_window_changed",
                "observed_top": {"pid": rec.window_sigs[0][0], "title": rec.window_sigs[0][1]},
                "current_top": {"pid": cur_sigs[0][0], "title": cur_sigs[0][1]},
                "age_ms": age_ms,
                "hint": "Active window changed since observation; call cua_observe to refresh state_id.",
            }

        drift_ratio = 0.0
        if rec.frame_thumb is not None and current_bgr is not None and np is not None:
            cur_thumb = _frame_thumb(current_bgr)
            if cur_thumb is not None and cur_thumb.shape == rec.frame_thumb.shape:
                drift_ratio = float(np.mean(np.abs(cur_thumb - rec.frame_thumb)) / 255.0)
                if drift_ratio > float(max_visual_drift):
                    with self._lock:
                        self._rejected_stale += 1
                    return {
                        "ok": False,
                        "error_code": "state_stale",
                        "reason": "visual_drift",
                        "drift_ratio": round(drift_ratio, 4),
                        "max_visual_drift": float(max_visual_drift),
                        "age_ms": age_ms,
                        "hint": "Screen content changed significantly since observation; call cua_observe to refresh state_id.",
                    }

        return {
            "ok": True,
            "state_id": sid,
            "age_ms": age_ms,
            "drift_ratio": round(drift_ratio, 4),
        }

    def stats(self) -> dict[str, Any]:
        now = self._clock()
        with self._lock:
            self._prune_locked(now)
            return {
                "active_states": len(self._records),
                "max_entries": self._max_entries,
                "default_ttl_s": self._default_ttl_s,
                "rejected_stale": self._rejected_stale,
                "rejected_expired": self._rejected_expired,
            }


def canonical_request_hash(args: dict[str, Any]) -> str:
    """Stable SHA-256 hash of a cua_do request payload (excluding idempotency_key)."""
    normalized = {k: v for k, v in (args or {}).items() if k != "idempotency_key"}
    blob = json.dumps(normalized, sort_keys=True, separators=(",", ":"), default=str).encode("utf-8")
    return hashlib.sha256(blob).hexdigest()


@dataclass
class _IdempotencyEntry:
    key: str
    request_hash: str
    status: str  # "running" | "completed"
    created_at: float
    expires_at: float
    result: dict[str, Any] | None = None
    result_bytes: int = 0


class BoundedIdempotencyStore:
    """Thread-safe reserve/join/replay store for `cua_do` mutations."""

    def __init__(
        self,
        *,
        records_max: int = 256,
        ttl_s: float = 300.0,
        result_bytes_max: int = 256 * 1024,
        clock: Callable[[], float] = time.monotonic,
    ) -> None:
        self._records_max = max(8, int(records_max))
        self._ttl_s = max(5.0, float(ttl_s))
        self._result_bytes_max = max(4096, int(result_bytes_max))
        self._clock = clock
        self._lock = threading.RLock()
        self._cond = threading.Condition(self._lock)
        self._records: OrderedDict[str, _IdempotencyEntry] = OrderedDict()
        self._replays = 0
        self._conflicts = 0

    def _prune_locked(self, now: float) -> None:
        # Expire BOTH completed and running entries: a running entry whose
        # caller died (timeout/crash) must not pin its key in `in_progress`
        # forever — begin() sets expires_at = now + ttl at reservation time.
        expired = [k for k, e in self._records.items() if e.expires_at <= now]
        for k in expired:
            self._records.pop(k, None)
        while len(self._records) > self._records_max:
            evicted = False
            for k, e in list(self._records.items()):
                if e.status == "completed":
                    self._records.pop(k, None)
                    evicted = True
                    break
            if not evicted:
                break

    def begin(
        self,
        key: str,
        request_hash: str,
        *,
        join_timeout_s: float = 15.0,
    ) -> tuple[str, dict[str, Any] | None]:
        k = str(key or "").strip()
        if not k or len(k) > 128:
            return (
                "invalid",
                {
                    "ok": False,
                    "error_code": "invalid_idempotency_key",
                    "reason": "idempotency_key must be 1..128 non-empty characters",
                },
            )
        deadline = self._clock() + max(0.1, float(join_timeout_s))
        with self._cond:
            while True:
                now = self._clock()
                self._prune_locked(now)
                existing = self._records.get(k)
                if existing is None:
                    self._records[k] = _IdempotencyEntry(
                        key=k,
                        request_hash=request_hash,
                        status="running",
                        created_at=now,
                        expires_at=now + self._ttl_s,
                    )
                    return ("execute", None)

                if existing.request_hash != request_hash:
                    self._conflicts += 1
                    return (
                        "conflict",
                        {
                            "ok": False,
                            "error_code": "idempotency_conflict",
                            "reason": f"idempotency_key '{k}' was already used with a different request payload",
                        },
                    )

                if existing.status == "completed" and existing.result is not None:
                    self._replays += 1
                    return ("replay", copy.deepcopy(existing.result))

                remaining = deadline - now
                if remaining <= 0:
                    return (
                        "in_progress",
                        {
                            "ok": False,
                            "error_code": "idempotency_in_progress",
                            "reason": f"request for idempotency_key '{k}' is still executing",
                        },
                    )
                self._cond.wait(timeout=min(remaining, 0.25))

    def complete(self, key: str, request_hash: str, result: dict[str, Any]) -> None:
        k = str(key or "").strip()
        now = self._clock()
        try:
            encoded_len = len(json.dumps(result, default=str).encode("utf-8"))
        except Exception:
            encoded_len = self._result_bytes_max + 1
        with self._cond:
            entry = self._records.get(k)
            if entry is None or entry.request_hash != request_hash:
                return
            if encoded_len <= self._result_bytes_max:
                entry.status = "completed"
                entry.result = copy.deepcopy(result)
                entry.result_bytes = encoded_len
                entry.expires_at = now + self._ttl_s
            else:
                # Response exceeds bounded replay budget (e.g. huge raw image); drop reservation cleanly.
                self._records.pop(k, None)
            self._cond.notify_all()

    def abort(self, key: str, request_hash: str) -> None:
        k = str(key or "").strip()
        with self._cond:
            entry = self._records.get(k)
            if entry is not None and entry.request_hash == request_hash and entry.status == "running":
                self._records.pop(k, None)
                self._cond.notify_all()

    def stats(self) -> dict[str, Any]:
        now = self._clock()
        with self._lock:
            self._prune_locked(now)
            return {
                "records": len(self._records),
                "records_max": self._records_max,
                "ttl_s": self._ttl_s,
                "replays": self._replays,
                "conflicts": self._conflicts,
            }
