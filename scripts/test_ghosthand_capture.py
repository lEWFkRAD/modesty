#!/usr/bin/env python3
"""Screen looks: always newer than the request, and never fast enough to fill the memory."""
from __future__ import annotations

import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path
from unittest import mock

import numpy as np

import ghosthand_vision_utils as vutils

try:
    import gi  # noqa: F401
except ImportError:  # the capture helper runs under the system Python, which has it
    sys.modules["gi"] = mock.MagicMock()
    sys.modules["gi.repository"] = mock.MagicMock()
import ghosthand_wayland_capture as capture  # noqa: E402


class TestLookBudget(unittest.TestCase):
    def looks(self, seconds: float, free_gb: float) -> int:
        now, end, done = 0.0, seconds, 0
        budget = capture.LookBudget(now)
        while now < end:
            wait = budget.wait_s(now, free_gb)
            done += wait == 0
            now += wait or 0.04
        return done

    def test_normal_use_is_not_slowed(self) -> None:
        budget = capture.LookBudget(0.0)
        self.assertEqual([budget.wait_s(i * 0.04, 40.0) for i in range(10)], [0.0] * 10)

    def test_nonstop_looking_is_capped(self) -> None:
        # 25 s is the longest GNOME was seen holding frames.
        self.assertLessEqual(self.looks(25.0, 40.0), 66)

    def test_low_memory_stops_looks(self) -> None:
        self.assertEqual(self.looks(5.0, 9.0), 0)


class TestFreshFrames(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        path = str(Path(tmp.name) / "frames.shm")
        self.writer = capture._ShmFrameWriter(path)
        self.addCleanup(self.writer.close)
        self.reader = vutils.WaylandShmDesktopCapture({"WAYLAND_DISPLAY": "wayland-0"}, shm_path=path)
        self.reader._ensure_helper_locked = lambda w, h: 0  # type: ignore[method-assign]
        self.addCleanup(self.reader._close_mmap)

    def publish(self, value: int, ts_ns: int) -> None:
        self.writer.publish(bytes([value]) * (8 * 4 * 4), 8, 4, 32, ts_ns)

    def test_waits_for_a_frame_newer_than_the_request(self) -> None:
        self.publish(1, time.monotonic_ns())

        def helper() -> None:
            while not self.writer.read_client_touch_ns():
                time.sleep(0.002)
            self.publish(2, time.monotonic_ns())

        t = threading.Thread(target=helper)
        t.start()
        got = self.reader.grab_bgr(startup_timeout_s=2.0)
        t.join()
        assert got is not None
        self.assertTrue(np.all(got[0] == 2))

    def test_an_old_frame_is_never_returned(self) -> None:
        self.publish(1, time.monotonic_ns())
        self.assertIsNone(self.reader.grab_bgr(startup_timeout_s=0.1))

    def test_publishing_keeps_a_request_made_meanwhile(self) -> None:
        self.publish(1, 1)
        self.writer._mm[32:40] = (12345).to_bytes(8, "little")
        self.publish(2, 2)
        self.assertEqual(self.writer.read_client_touch_ns(), 12345)


if __name__ == "__main__":
    unittest.main()
