#!/usr/bin/env python3
"""Unit tests for scripts/browser_mcp.py (tool surface, upload policy, formatting, dispatch)."""
from __future__ import annotations

import json
import os
import socket
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

SCRIPTS_DIR = Path(__file__).resolve().parent
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

import browser_mcp  # type: ignore


def _use_temp_home(test: unittest.TestCase) -> None:
    """Uploads from /root are blocked, so these tests can't rely on the real home when run as root."""
    home = tempfile.TemporaryDirectory()
    test.addCleanup(home.cleanup)
    patcher = mock.patch.dict(os.environ, {"HOME": home.name})
    patcher.start()
    test.addCleanup(patcher.stop)


class ToolSurfaceTests(unittest.TestCase):
    def test_tool_names_unique_and_schemas_json_serializable(self):
        names = [t["name"] for t in browser_mcp.TOOLS]
        self.assertEqual(len(names), len(set(names)))
        json.dumps(browser_mcp.TOOLS)
        expected = {
            "browser_open", "browser_snapshot", "browser_click", "browser_hover",
            "browser_drag", "browser_upload", "browser_network", "browser_downloads",
            "browser_type", "browser_press", "browser_select", "browser_scroll",
            "browser_wait", "browser_navigate", "browser_tabs", "browser_screenshot",
            "browser_extract", "browser_eval", "browser_cookies", "browser_console",
        }
        self.assertEqual(set(names), expected)

    def test_click_allows_xy_without_selector(self):
        schema = next(t for t in browser_mcp.TOOLS if t["name"] == "browser_click")["inputSchema"]
        self.assertNotIn("required", schema)
        self.assertIn("x", schema["properties"])
        self.assertIn("human", schema["properties"])


class UploadPathPolicyTests(unittest.TestCase):
    def test_accepts_file_in_home_or_tmp(self):
        with tempfile.NamedTemporaryFile(dir="/tmp", delete=False) as fh:
            fh.write(b"abc")
            p = Path(fh.name)
        try:
            out = browser_mcp._validate_upload_paths([str(p)])
            self.assertEqual(len(out), 1)
            self.assertTrue(Path(out[0]).is_file())
        finally:
            p.unlink(missing_ok=True)

    def test_rejects_outside_roots_missing_dir_and_empty(self):
        with self.assertRaises(ValueError) as ctx:
            browser_mcp._validate_upload_paths(["/etc/passwd"])
        self.assertIn("home directory", str(ctx.exception))
        with self.assertRaises(ValueError):
            browser_mcp._validate_upload_paths(["/nonexistent/modesty-upload.txt"])
        with self.assertRaises(ValueError):
            browser_mcp._validate_upload_paths([str(Path.home())])
        with self.assertRaises(ValueError):
            browser_mcp._validate_upload_paths([])
        with self.assertRaises(ValueError):
            browser_mcp._validate_upload_paths([f"/tmp/{i}" for i in range(11)])

    def test_expands_tilde(self):
        _use_temp_home(self)
        p = Path.home() / ".modesty-browser-test-upload.txt"
        p.write_text("x")
        try:
            out = browser_mcp._validate_upload_paths(["~/.modesty-browser-test-upload.txt"])
            self.assertEqual(out[0], str(p.resolve()))
        finally:
            p.unlink(missing_ok=True)


class UrlPolicyTests(unittest.TestCase):
    def test_blocks_private_and_bad_schemes(self):
        for bad in [
            "file:///etc/passwd",
            "http://127.0.0.1/",
            "http://169.254.169.254/latest/meta-data/",
            "http://10.0.0.5/",
            "http://[::1]/",
        ]:
            with self.assertRaises(ValueError, msg=bad):
                browser_mcp.validate_url(bad)
        fake_public_dns = [(socket.AF_INET, socket.SOCK_STREAM, 6, "", ("93.184.216.34", 443))]
        with mock.patch.object(browser_mcp.socket, "getaddrinfo", return_value=fake_public_dns):
            self.assertTrue(browser_mcp.validate_url("https://example.com/"))
        self.assertEqual(
            browser_mcp.validate_url("http://127.0.0.1:8080/x", allow_localhost=True),
            "http://127.0.0.1:8080/x",
        )


class FormattingTests(unittest.TestCase):
    def test_page_response_includes_frames_dialogs_shadow_and_masks_password(self):
        res = {
            "tab_id": "t1",
            "title": "T",
            "url": "https://example.com/",
            "scroll": {"x": 0, "y": 0},
            "tabs": [],
            "elements": [
                {"ref": "@e1", "tag": "button", "label": "Go"},
                {"ref": "@e2", "tag": "input:password", "label": "PW", "value": "***"},
                {"ref": "@e3", "tag": "a", "label": "Pay", "frame_url": "https://pay.example/x"},
            ],
            "frames": [
                {"url": "https://example.com/", "depth": 0},
                {"url": "https://pay.example/x", "depth": 1},
            ],
            "frame_text": "[iframe https://pay.example/x]\nPay inside",
            "shadow_text": "shadow:shade",
            "has_password_field": True,
            "captcha_detected": False,
            "dialogs": [{"type": "alert", "message": "hi"}],
            "html": "<body><p>Hello <b>world</b></p></body>",
            "text": "Hello world",
            "links_top_15": [],
        }
        out = browser_mcp._format_page_response(res, include_markdown=True)
        self.assertEqual(out["frames"], [{"url": "https://pay.example/x", "depth": 1}])
        self.assertIn("Pay inside", out["frame_text"])
        self.assertIn("shadow:shade", out["markdown"])
        self.assertTrue(out["has_password_field"])
        self.assertEqual(out["dialogs"], [{"type": "alert", "message": "hi"}])
        els = "\n".join(out["interactive_elements"])
        self.assertIn("(in iframe)", els)
        self.assertIn('val="***"', els)
        self.assertNotIn("secret", json.dumps(out))

    def test_short_frame_list_is_omitted(self):
        res = {"elements": [], "frames": [{"url": "https://example.com/", "depth": 0}], "html": "", "text": ""}
        out = browser_mcp._format_page_response(res, include_markdown=False)
        self.assertNotIn("frames", out)


class DispatchTests(unittest.TestCase):
    def setUp(self):
        self.sent: list[dict] = []

        def fake_request(payload, timeout_s=35.0):
            self.sent.append(dict(payload))
            return {"ok": True, "tab_id": "t1", "elements": [], "html": "", "text": "", "frames": []}

        self.patch = mock.patch.object(browser_mcp.DAEMON, "request", side_effect=fake_request)
        self.patch.start()

    def tearDown(self):
        self.patch.stop()

    def test_click_with_xy_payload(self):
        browser_mcp._call_tool("browser_click", {"x": 10, "y": 20, "button": "right", "human": False})
        req = self.sent[-1]
        self.assertEqual(req["action"], "click")
        self.assertEqual(req["x"], 10.0)
        self.assertEqual(req["y"], 20.0)
        self.assertEqual(req["button"], "right")
        self.assertIs(req["human"], False)
        self.assertEqual(req["selector"], "")

    def test_click_requires_selector_or_xy(self):
        with self.assertRaises(ValueError):
            browser_mcp._call_tool("browser_click", {})

    def test_hover_and_drag_and_scroll_payloads(self):
        browser_mcp._call_tool("browser_hover", {"selector": "@e1", "human": False})
        self.assertEqual(self.sent[-1]["action"], "hover")
        self.assertIs(self.sent[-1]["human"], False)
        browser_mcp._call_tool("browser_drag", {"from_selector": "#a", "to_selector": "#b"})
        self.assertEqual(self.sent[-1]["action"], "drag")
        self.assertEqual(self.sent[-1]["from_selector"], "#a")
        browser_mcp._call_tool("browser_scroll", {"direction": "down", "human": False})
        self.assertIs(self.sent[-1]["human"], False)
        with self.assertRaises(ValueError):
            browser_mcp._call_tool("browser_drag", {"from_selector": "#a"})

    def test_network_and_downloads_dispatch(self):
        browser_mcp._call_tool("browser_network", {"filter": "/api", "limit": 5, "clear": True})
        self.assertEqual(self.sent[-1]["action"], "network")
        self.assertEqual(self.sent[-1]["filter"], "/api")
        self.assertEqual(self.sent[-1]["limit"], 5)
        self.assertIs(self.sent[-1]["clear"], True)
        browser_mcp._call_tool("browser_downloads", {"action": "list"})
        self.assertEqual(self.sent[-1]["action"], "downloads")
        self.assertEqual(self.sent[-1]["sub_action"], "list")

    def test_upload_dispatches_resolved_paths(self):
        _use_temp_home(self)
        p = Path.home() / ".modesty-browser-dispatch-test.txt"
        p.write_text("x")
        try:
            browser_mcp._call_tool("browser_upload", {"selector": "#file", "paths": [str(p)]})
        finally:
            p.unlink(missing_ok=True)
        self.assertEqual(self.sent[-1]["action"], "upload")
        self.assertEqual(self.sent[-1]["paths"], [str(p.resolve())])
        self.assertEqual(self.sent[-1]["selector"], "#file")


if __name__ == "__main__":
    unittest.main()
