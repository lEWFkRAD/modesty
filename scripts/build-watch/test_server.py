#!/usr/bin/env python3
"""Tests for the Build Watch server. Run: python3 scripts/build-watch/test_server.py"""
import json
import os
import sys
import tempfile
import threading
import unittest
import urllib.error
import urllib.request
from http.server import ThreadingHTTPServer

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import server  # noqa: E402


class BuildWatchServerTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.store = server.Store(self.tmp.name)
        self.srv = ThreadingHTTPServer(("127.0.0.1", 0), server.make_handler(self.store))
        self.base = f"http://127.0.0.1:{self.srv.server_address[1]}"
        threading.Thread(target=self.srv.serve_forever, daemon=True).start()

    def tearDown(self):
        self.srv.shutdown()
        self.srv.server_close()
        self.tmp.cleanup()

    def get(self, path, headers=None):
        req = urllib.request.Request(self.base + path, headers=headers or {})
        try:
            with urllib.request.urlopen(req) as r:
                return r.status, r.read(), r.headers
        except urllib.error.HTTPError as e:
            with e:
                return e.code, e.read(), e.headers

    def post(self, path, obj, ctype="application/json"):
        req = urllib.request.Request(self.base + path, data=json.dumps(obj).encode(),
                                     headers={"Content-Type": ctype})
        try:
            with urllib.request.urlopen(req) as r:
                return r.status, json.loads(r.read())
        except urllib.error.HTTPError as e:
            with e:
                return e.code, json.loads(e.read() or b"{}")

    def state(self, sid):
        return json.loads(self.get(f"/api/state?session={sid}")[1])

    def file(self, sid, path):
        return json.loads(self.get(f"/api/file?session={sid}&path={path}")[1])

    def test_probe_and_page(self):
        code, body, _ = self.get("/api/plugins")
        self.assertEqual(code, 200)
        self.assertEqual(json.loads(body)["plugins"][0]["id"], "build-watch")
        code, body, headers = self.get("/")
        self.assertEqual(code, 200)
        self.assertIn(b"bw:ready", body)
        self.assertIsNone(headers.get("Access-Control-Allow-Origin"))

    def test_stream_then_done_keeps_html(self):
        self.post("/api/draft", {"session": "s1", "path": "/w/a.html", "html": "<p>1", "streaming": True})
        self.post("/api/draft", {"session": "s1", "path": "/w/a.html", "html": "<p>1</p>", "streaming": True})
        st = self.state("s1")
        self.assertTrue(st["files"][0]["streaming"])
        self.post("/api/draft", {"session": "s1", "streaming": False})
        st = self.state("s1")
        self.assertFalse(st["files"][0]["streaming"])
        self.assertEqual([e["kind"] for e in st["events"]], ["start", "done"])
        f = self.file("s1", "/w/a.html")
        self.assertEqual(f["html"], "<p>1</p>")
        self.assertIsNone(f["prev"])

    def test_second_write_keeps_previous_version(self):
        for html in ("<p>one</p>", "<p>two</p>"):
            self.post("/api/draft", {"session": "s1", "path": "a.html", "html": html[:4], "streaming": True})
            self.post("/api/draft", {"session": "s1", "path": "a.html", "html": html, "streaming": True})
            self.post("/api/draft", {"session": "s1", "streaming": False})
        f = self.file("s1", "a.html")
        self.assertEqual((f["prev"], f["html"]), ("<p>one</p>", "<p>two</p>"))
        self.assertEqual(self.state("s1")["files"][0]["writes"], 2)

    def test_sessions_do_not_leak_into_each_other(self):
        self.post("/api/draft", {"session": "s1", "path": "a.html", "html": "<p>a</p>"})
        self.post("/api/draft", {"session": "s2", "path": "b.html", "html": "<p>b</p>"})
        st = self.state("s3")
        self.assertEqual(st["files"], [])
        self.assertEqual(st["otherSession"], "s2")
        self.assertEqual([f["path"] for f in self.state("s1")["files"]], ["a.html"])
        self.assertEqual(self.state("auto")["session"], "s2")
        self.assertEqual(len(self.state("s1")["files"]), 1)

    def test_several_files_in_one_session(self):
        self.post("/api/draft", {"session": "s1", "path": "a.html", "html": "<p>a</p>"})
        self.post("/api/draft", {"session": "s1", "path": "b.html", "html": "<p>b</p>"})
        self.assertEqual([f["path"] for f in self.state("s1")["files"]], ["b.html", "a.html"])

    def test_rejects_cross_site_shapes(self):
        code, _ = self.post("/api/draft", {"session": "x", "html": "<p>"}, ctype="text/plain")
        self.assertEqual(code, 415)
        code, _, _ = self.get("/api/state", headers={"Host": "evil.example:8777"})
        self.assertEqual(code, 403)

    def test_raw_view_is_sandboxed(self):
        self.post("/api/draft", {"session": "s1", "path": "/w/a.html", "html": "<p>a</p>"})
        code, body, headers = self.get("/view/raw?session=s1&path=/w/a.html")
        self.assertEqual((code, body), (200, b"<p>a</p>"))
        self.assertIn("sandbox", headers.get("Content-Security-Policy"))

    def test_state_survives_restart_and_reads_old_drafts(self):
        self.post("/api/draft", {"session": "s1", "path": "a.html", "html": "<p>a</p>"})
        self.store._save_now()
        again = server.Store(self.tmp.name)
        again.load()
        self.assertEqual(again.file("s1", "a.html")["html"], "<p>a</p>")
        with tempfile.TemporaryDirectory() as d:
            with open(os.path.join(d, "drafts.jsonl"), "w") as f:
                f.write(json.dumps({"session": "old", "path": "o.html", "html": "<p>1"}) + "\n")
                f.write("not json\n")
                f.write(json.dumps({"session": "old", "path": "o.html", "html": "<p>1</p>"}) + "\n")
            legacy = server.Store(d)
            legacy.load()
            self.assertEqual(legacy.file("old", "o.html")["html"], "<p>1</p>")
            self.assertIsNone(legacy.file("old", "o.html")["prev"])
            self.assertEqual(legacy.events, [])


if __name__ == "__main__":
    unittest.main()
