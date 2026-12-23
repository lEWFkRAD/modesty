#!/usr/bin/env python3
"""Unit tests for Ghosthand NOCA-inspired guards (state_id + idempotency)."""
from __future__ import annotations

import threading
import time
import unittest

import numpy as np

from ghosthand_guards import (
    BoundedIdempotencyStore,
    ObservationStateStore,
    canonical_request_hash,
)


class FakeClock:
    def __init__(self, start: float = 100.0) -> None:
        self.t = start

    def __call__(self) -> float:
        return self.t

    def advance(self, dt: float) -> None:
        self.t += dt


class TestObservationStateStore(unittest.TestCase):
    def test_valid_state_passes_and_expires_after_ttl(self) -> None:
        clk = FakeClock()
        store = ObservationStateStore(default_ttl_s=30.0, clock=clk)
        frame = np.full((108, 192, 3), 40, dtype=np.uint8)
        wins = [{"pid": 101, "title": "Editor", "active": True}]
        sid = store.mint(workspace="ghost", windows=wins, bgr=frame, target_win=wins[0])

        ok = store.verify(sid, workspace="ghost", current_windows=wins, current_bgr=frame)
        self.assertTrue(ok["ok"])
        self.assertEqual(ok["drift_ratio"], 0.0)

        clk.advance(31.0)
        expired = store.verify(sid, workspace="ghost", current_windows=wins, current_bgr=frame)
        self.assertFalse(expired["ok"])
        self.assertEqual(expired["error_code"], "state_expired")

    def test_rejects_visual_drift_window_change_and_workspace_mismatch(self) -> None:
        clk = FakeClock()
        store = ObservationStateStore(default_ttl_s=30.0, clock=clk)
        frame_a = np.full((108, 192, 3), 20, dtype=np.uint8)
        frame_b = np.full((108, 192, 3), 220, dtype=np.uint8)
        wins_a = [{"pid": 101, "title": "Editor", "active": True}]
        wins_b = [{"pid": 202, "title": "Confirm Delete", "active": True}]

        sid = store.mint(workspace="ghost", windows=wins_a, bgr=frame_a, target_win=wins_a[0])

        # Workspace mismatch
        wrong_ws = store.verify(sid, workspace="desktop", current_windows=wins_a, current_bgr=frame_a)
        self.assertFalse(wrong_ws["ok"])
        self.assertEqual(wrong_ws["error_code"], "state_workspace_mismatch")

        # Target window disappeared
        gone = store.verify(sid, workspace="ghost", current_windows=wins_b, current_bgr=frame_a)
        self.assertFalse(gone["ok"])
        self.assertEqual(gone["error_code"], "state_stale")
        self.assertEqual(gone["reason"], "target_window_gone")

        # Visual drift (dialog popped up inside same window)
        drifted = store.verify(sid, workspace="ghost", current_windows=wins_a, current_bgr=frame_b)
        self.assertFalse(drifted["ok"])
        self.assertEqual(drifted["error_code"], "state_stale")
        self.assertEqual(drifted["reason"], "visual_drift")
        self.assertGreater(drifted["drift_ratio"], 0.5)

    def test_unknown_state_rejected(self) -> None:
        store = ObservationStateStore()
        res = store.verify("ghs_nonexistent", workspace="ghost", current_windows=[])
        self.assertFalse(res["ok"])
        self.assertEqual(res["error_code"], "state_not_found")


class TestBoundedIdempotencyStore(unittest.TestCase):
    def test_replay_conflict_and_abort(self) -> None:
        clk = FakeClock()
        store = BoundedIdempotencyStore(records_max=16, ttl_s=60.0, clock=clk)

        h1 = canonical_request_hash({"action": "click", "x": 100, "y": 200, "idempotency_key": "k1"})
        h1_same = canonical_request_hash({"action": "click", "x": 100, "y": 200, "idempotency_key": "k-other"})
        h2 = canonical_request_hash({"action": "click", "x": 999, "y": 200})
        self.assertEqual(h1, h1_same)
        self.assertNotEqual(h1, h2)

        mode, res = store.begin("k1", h1)
        self.assertEqual(mode, "execute")
        self.assertIsNone(res)

        store.complete("k1", h1, {"ok": True, "clicks": 1})

        # Exact replay returns stored result
        mode2, res2 = store.begin("k1", h1)
        self.assertEqual(mode2, "replay")
        self.assertEqual(res2, {"ok": True, "clicks": 1})

        # Same key with different payload -> conflict
        mode3, err3 = store.begin("k1", h2)
        self.assertEqual(mode3, "conflict")
        self.assertEqual(err3["error_code"], "idempotency_conflict")

        # Abort releases reservation for clean retry
        mode4, _ = store.begin("k2", h2)
        self.assertEqual(mode4, "execute")
        store.abort("k2", h2)
        mode5, _ = store.begin("k2", h2)
        self.assertEqual(mode5, "execute")

    def test_running_entry_expires_after_ttl(self) -> None:
        clk = FakeClock()
        store = BoundedIdempotencyStore(records_max=16, ttl_s=60.0, clock=clk)
        h = canonical_request_hash({"action": "click", "x": 1, "y": 2})

        mode, _ = store.begin("k-stuck", h)
        self.assertEqual(mode, "execute")
        # Caller died without complete()/abort(): key must not stay in_progress forever.
        clk.advance(61.0)
        mode2, _ = store.begin("k-stuck", h)
        self.assertEqual(mode2, "execute")
        store.complete("k-stuck", h, {"ok": True})

    def test_concurrent_duplicate_joins_inflight_execution(self) -> None:
        store = BoundedIdempotencyStore()
        h = canonical_request_hash({"action": "type", "text": "hello"})
        mode, _ = store.begin("k-join", h)
        self.assertEqual(mode, "execute")

        joined: dict[str, object] = {}

        def waiter() -> None:
            m, r = store.begin("k-join", h, join_timeout_s=5.0)
            joined["mode"] = m
            joined["res"] = r

        t = threading.Thread(target=waiter)
        t.start()
        time.sleep(0.05)
        store.complete("k-join", h, {"ok": True, "typed": "hello"})
        t.join(timeout=2.0)

        self.assertEqual(joined.get("mode"), "replay")
        self.assertEqual(joined.get("res"), {"ok": True, "typed": "hello"})


if __name__ == "__main__":
    unittest.main()
