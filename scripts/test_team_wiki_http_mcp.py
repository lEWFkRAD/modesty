#!/usr/bin/env python3
"""Unit and HTTP integration tests for scripts/team_wiki_http_mcp.py."""
from __future__ import annotations

import json
import tempfile
import threading
import unittest
import urllib.error
import urllib.request
from pathlib import Path

import team_wiki_http_mcp as tw


class TeamWikiHttpMcpTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name) / "wiki"
        self.root.mkdir()
        (self.root / "ASSIGNMENTS.md").write_text("# Firm SOPs\nCheck trial balance.\n", encoding="utf-8")
        self.tokens_file = Path(self.tmp.name) / "tokens.json"
        self.robin_tok = tw.issue_token(self.tokens_file, "robin", "staff")
        self.cameron_tok = tw.issue_token(self.tokens_file, "cameron", "staff")
        self.service = tw.WikiService(self.root, self.tokens_file)
        self.server = tw.ThreadedHttpServer(("127.0.0.1", 0), tw.make_handler(self.service))
        self.port = self.server.server_address[1]
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()

    def tearDown(self) -> None:
        self.server.shutdown()
        self.server.server_close()
        self.tmp.cleanup()

    def _post(self, payload: dict, token: str | None) -> tuple[int, dict]:
        headers = {"Content-Type": "application/json"}
        if token:
            headers["Authorization"] = f"Bearer {token}"
        req = urllib.request.Request(
            f"http://127.0.0.1:{self.port}/mcp",
            data=json.dumps(payload).encode("utf-8"),
            headers=headers,
            method="POST",
        )
        try:
            with urllib.request.urlopen(req, timeout=5) as resp:
                return resp.status, json.loads(resp.read().decode("utf-8"))
        except urllib.error.HTTPError as exc:
            return exc.code, json.loads(exc.read().decode("utf-8"))

    def test_auth_required_and_rejects_bad_token(self) -> None:
        code, _ = self._post({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}, None)
        self.assertEqual(code, 401)
        code2, _ = self._post({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}, "tw_robin_wrong")
        self.assertEqual(code2, 401)

    def test_read_and_per_user_write_confinement(self) -> None:
        code, init = self._post({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}, self.robin_tok)
        self.assertEqual(code, 200)
        self.assertEqual(init["result"]["serverInfo"]["name"], "contoso-team-wiki-http")

        # Robin can read shared SOPs
        _, read_res = self._post(
            {"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "wiki_read", "arguments": {"path": "ASSIGNMENTS.md"}}},
            self.robin_tok,
        )
        self.assertFalse(read_res["result"]["isError"])
        self.assertIn("trial balance", read_res["result"]["content"][0]["text"])

        # Robin can write inside robin/ and SSNs/secrets get scrubbed
        _, write_ok = self._post(
            {
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": "wiki_write",
                    "arguments": {"path": "robin/notes.md", "content": "Client SSN 123-45-6789 key sk-abcdefghijklmnopqrstuvwxyz"},
                },
            },
            self.robin_tok,
        )
        self.assertFalse(write_ok["result"]["isError"])
        written = (self.root / "robin" / "notes.md").read_text(encoding="utf-8")
        self.assertIn("[REDACTED_SSN]", written)
        self.assertIn("[REDACTED_SECRET]", written)
        self.assertNotIn("123-45-6789", written)

        # Robin CANNOT write into cameron/
        _, write_denied = self._post(
            {
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": {"name": "wiki_write", "arguments": {"path": "cameron/hijack.md", "content": "nope"}},
            },
            self.robin_tok,
        )
        self.assertTrue(write_denied["result"]["isError"])
        self.assertFalse((self.root / "cameron" / "hijack.md").exists())

        # Path traversal blocked
        _, trav = self._post(
            {
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": {"name": "wiki_read", "arguments": {"path": "../tokens.json"}},
            },
            self.robin_tok,
        )
        self.assertTrue(trav["result"]["isError"])

        # Attributed wiki_log entry
        _, log_res = self._post(
            {
                "jsonrpc": "2.0",
                "id": 6,
                "method": "tools/call",
                "params": {"name": "wiki_log", "arguments": {"entry": "Closed Q4 bank rec."}},
            },
            self.cameron_tok,
        )
        self.assertFalse(log_res["result"]["isError"])
        log_text = (self.root / "log.md").read_text(encoding="utf-8")
        self.assertIn("(cameron) Closed Q4 bank rec.", log_text)


if __name__ == "__main__":
    unittest.main()
