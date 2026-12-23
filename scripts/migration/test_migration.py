"""Unit tests for the Hermes -> Modesty memory, skill, and archive migration toolkit."""
from __future__ import annotations

import http.server
import json
import os
import sqlite3
import sys
import tempfile
import threading
import unittest
from pathlib import Path

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import hermes_archive_mcp as archive
import merge_hermes_memories as merge_mem
import migrate_honcho_to_hindsight as honcho_mig


class TestHonchoMigration(unittest.TestCase):
    def test_bank_routing_secret_scrubbing_and_idempotency(self) -> None:
        records = [
            {"workspace": "contoso", "peer": "robin-work", "kind": "card", "content": "Prefers Excel tie-outs; bearer secret_token_1234567890abcdef"},
            {"workspace": "contoso", "peer": "robin-work", "kind": "card", "content": "Prefers Excel tie-outs; bearer secret_token_1234567890abcdef"},
            {"workspace": "contoso", "peer": "firm-general", "kind": "conclusion", "content": "Station is read-only for accounting shares."},
            {"workspace": "contoso", "peer": "accounting", "kind": "conclusion", "content": "Use OA citations for GA sales tax."},
        ]
        batches = honcho_mig.build_hindsight_batches(records, honcho_mig.DEFAULT_STAFF_BANK_MAP, "firm-shared")
        self.assertEqual(set(batches.keys()), {"staff-robin-work", "firm-shared", "accounting"})
        # Duplicate record deduplicated by deterministic document_id
        self.assertEqual(len(batches["staff-robin-work"]), 1)
        self.assertIn("[REDACTED]", batches["staff-robin-work"][0]["content"])
        self.assertNotIn("secret_token_1234567890abcdef", batches["staff-robin-work"][0]["content"])

    def test_live_http_roundtrip_mock_honcho_to_hindsight(self) -> None:
        received: list[tuple[str, dict]] = []

        class MockHandler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *args):  # noqa: ANN002
                return

            def do_GET(self):
                routes = {
                    "/v3/workspaces": {"items": [{"id": "contoso"}]},
                    "/v3/workspaces/contoso/peers": {"items": [{"id": "cameron"}, {"id": "firm"}]},
                    "/v3/workspaces/contoso/peers/cameron/card": {"peer_card": ["Reviews QBO reconciliations."]},
                    "/v3/workspaces/contoso/peers/cameron/conclusions?size=500": {"items": []},
                    "/v3/workspaces/contoso/peers/firm/card": {"peer_card": []},
                    "/v3/workspaces/contoso/peers/firm/conclusions?size=500": {"items": [{"content": "Monthly close runs on business day 5."}]},
                }
                if self.path in routes:
                    raw = json.dumps(routes[self.path]).encode("utf-8")
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    self.send_header("Content-Length", str(len(raw)))
                    self.end_headers()
                    self.wfile.write(raw)
                else:
                    self.send_response(404)
                    self.end_headers()

            def do_POST(self):
                length = int(self.headers.get("Content-Length", "0"))
                body = json.loads(self.rfile.read(length).decode("utf-8"))
                received.append((self.path, body))
                raw = b'{"ok":true}'
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(raw)))
                self.end_headers()
                self.wfile.write(raw)

        srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), MockHandler)
        t = threading.Thread(target=srv.serve_forever, daemon=True)
        t.start()
        try:
            url = f"http://127.0.0.1:{srv.server_address[1]}"
            recs = honcho_mig.fetch_honcho_records(url)
            self.assertEqual(len(recs), 2)
            batches = honcho_mig.build_hindsight_batches(recs, honcho_mig.DEFAULT_STAFF_BANK_MAP, "firm-shared")
            retained = honcho_mig.push_to_hindsight(url, batches)
            self.assertEqual(retained, {"staff-cameron": 1, "firm-shared": 1})
            paths = {p for p, _ in received}
            self.assertEqual(paths, {"/v1/default/banks/staff-cameron/memories", "/v1/default/banks/firm-shared/memories"})
        finally:
            srv.shutdown()
            srv.server_close()


class TestMergeMemories(unittest.TestCase):
    def test_merge_deduplicates_and_creates_backup(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            hdir = Path(tmp) / "hermes"
            mdir = Path(tmp) / "modesty"
            hdir.mkdir()
            mdir.mkdir()
            (hdir / "MEMORY.md").write_text("# Memory\n- Existing fact\n- New firm fact\n", encoding="utf-8")
            (mdir / "MEMORY.md").write_text("# Modesty Memory\n- existing fact\n", encoding="utf-8")

            dry = merge_mem.run_merge(hdir, mdir, apply=False)
            self.assertEqual(dry["files"]["MEMORY.md"]["added"], 1)
            self.assertEqual(dry["files"]["MEMORY.md"]["skipped_dupes"], 1)
            self.assertNotIn("New firm fact", (mdir / "MEMORY.md").read_text(encoding="utf-8"))

            applied = merge_mem.run_merge(hdir, mdir, apply=True)
            self.assertEqual(applied["files"]["MEMORY.md"]["status"], "updated")
            self.assertTrue(Path(applied["files"]["MEMORY.md"]["backup"]).is_file())
            final = (mdir / "MEMORY.md").read_text(encoding="utf-8")
            self.assertIn("New firm fact", final)

            # Re-running is a no-op
            again = merge_mem.run_merge(hdir, mdir, apply=True)
            self.assertEqual(again["files"]["MEMORY.md"]["added"], 0)


class TestHermesArchiveMcp(unittest.TestCase):
    def test_readonly_fts_search_and_session_read(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            db = Path(tmp) / "state.db"
            con = sqlite3.connect(db)
            con.executescript(
                """
                CREATE TABLE sessions (
                    id TEXT PRIMARY KEY, title TEXT, profile_name TEXT,
                    model TEXT, started_at TEXT, ended_at TEXT, cwd TEXT
                );
                CREATE TABLE messages (
                    id INTEGER PRIMARY KEY, session_id TEXT, role TEXT,
                    content TEXT, tool_name TEXT, tool_calls TEXT, timestamp TEXT
                );
                CREATE VIRTUAL TABLE messages_fts USING fts5(content, tool_name, tool_calls, content='messages', content_rowid='id');
                INSERT INTO sessions VALUES ('s1', 'GA Sales Tax Check', 'accounting', 'qwen', '2026-10-15T10:00:00Z', '2026-10-15T10:10:00Z', '/work');
                INSERT INTO messages VALUES (1, 's1', 'user', 'Verify Georgia sales tax rate for Q3 workpaper', NULL, NULL, '2026-10-15T10:00:00Z');
                INSERT INTO messages VALUES (2, 's1', 'tool', 'raw huge tool json blob', 'terminal', NULL, '2026-10-15T10:01:00Z');
                INSERT INTO messages VALUES (3, 's1', 'assistant', 'Georgia state rate is 4% plus local option.', NULL, NULL, '2026-10-15T10:02:00Z');
                INSERT INTO messages_fts(rowid, content, tool_name, tool_calls) SELECT id, content, tool_name, tool_calls FROM messages;
                """
            )
            con.close()

            listed = archive.handle_rpc({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}, [db])
            assert listed is not None
            self.assertEqual([t["name"] for t in listed["result"]["tools"]], [
                "hermes_archive_status",
                "hermes_archive_search",
                "hermes_archive_read_session",
            ])

            search_resp = archive.handle_rpc({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {"name": "hermes_archive_search", "arguments": {"query": "Georgia sales tax"}},
            }, [db])
            assert search_resp is not None
            self.assertFalse(search_resp["result"]["isError"])
            sdata = json.loads(search_resp["result"]["content"][0]["text"])
            self.assertEqual(sdata["count"], 1)
            self.assertEqual(sdata["hits"][0]["session_id"], "s1")

            read_resp = archive.handle_rpc({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {"name": "hermes_archive_read_session", "arguments": {"session_id": "s1"}},
            }, [db])
            assert read_resp is not None
            rdata = json.loads(read_resp["result"]["content"][0]["text"])
            self.assertTrue(rdata["found"])
            # Tool blob excluded by default
            self.assertEqual(rdata["message_count"], 2)
            self.assertEqual([m["role"] for m in rdata["messages"]], ["user", "assistant"])


if __name__ == "__main__":
    unittest.main()
