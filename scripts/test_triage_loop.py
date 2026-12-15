"""Unit tests for scripts/triage_loop.py using temporary rsi.db fixtures."""

import datetime as dt
import json
import os
import shlex
import sqlite3
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT_DIR = Path(__file__).resolve().parent
REPO_ROOT = SCRIPT_DIR.parent
sys.path.insert(0, str(SCRIPT_DIR))

import triage_loop  # noqa: E402


def iso_utc(value: dt.datetime) -> str:
    return value.astimezone(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def build_fixture_db(path: Path) -> dt.datetime:
    """Create a small rsi.db fixture with recent and old anomaly turns."""
    now = dt.datetime.now(dt.timezone.utc)
    conn = sqlite3.connect(str(path))
    conn.execute(
        """
        CREATE TABLE turns (
            id TEXT PRIMARY KEY,
            ts TEXT NOT NULL,
            model TEXT NOT NULL,
            anomaly_tags TEXT NOT NULL DEFAULT '[]',
            decode_tok_s REAL NOT NULL DEFAULT 0.0
        )
        """
    )
    rows = [
        ("t-recent-1", iso_utc(now - dt.timedelta(hours=1)), "qwen4",
         ["tir_bypass_burst", "low_decode_tps"], 50.0),
        ("t-recent-2", iso_utc(now - dt.timedelta(hours=2)), "qwen4",
         ["tir_bypass_burst"], 140.0),
        ("t-recent-3", iso_utc(now - dt.timedelta(hours=3)), "inkling2-mini",
         ["kv_rollback_spike"], 90.0),
        ("t-clean", iso_utc(now - dt.timedelta(hours=4)), "qwen4", [], 150.0),
        ("t-old-bypass", iso_utc(now - dt.timedelta(days=30)), "qwen4",
         ["tir_bypass_burst"], 60.0),
        ("t-old-error", iso_utc(now - dt.timedelta(days=30)), "qwen4",
         ["tir_error_retry"], 60.0),
    ]
    conn.executemany(
        "INSERT INTO turns (id, ts, model, anomaly_tags, decode_tok_s) VALUES (?, ?, ?, ?, ?)",
        [(rid, ts, model, json.dumps(tags), tps) for rid, ts, model, tags, tps in rows],
    )
    conn.commit()
    conn.close()
    return now


class TriageLoopTests(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.tmp = Path(self._tmp.name)
        self.db = self.tmp / "rsi.db"
        self.now = build_fixture_db(self.db)

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def run_cli(self, args: list[str]) -> subprocess.CompletedProcess:
        return subprocess.run(
            [sys.executable, str(SCRIPT_DIR / "triage_loop.py"), *args],
            cwd=str(REPO_ROOT),
            capture_output=True,
            text=True,
            timeout=60,
            check=False,
        )

    def test_ingest_clusters_tags_and_maps_playbook(self) -> None:
        res = self.run_cli(
            ["ingest", "--rsi-db", str(self.db), "--days", "7", "--json"]
        )
        self.assertEqual(res.returncode, 0, res.stderr)
        payload = json.loads(res.stdout)
        self.assertEqual(payload["days"], 7)
        clusters = {c["tag"]: c for c in payload["clusters"]}
        self.assertEqual(
            set(clusters),
            {"tir_bypass_burst", "low_decode_tps", "kv_rollback_spike"},
        )
        bypass = clusters["tir_bypass_burst"]
        self.assertEqual(bypass["count"], 2)
        self.assertEqual(set(bypass["turn_ids"]), {"t-recent-1", "t-recent-2"})
        self.assertNotIn("t-old-bypass", bypass["turn_ids"])
        self.assertEqual(bypass["level"], "L2")
        self.assertIn("cargo test", bypass["repro_cmd"])
        low = clusters["low_decode_tps"]
        self.assertEqual(low["count"], 1)
        self.assertEqual(low["level"], "L3")
        self.assertIn("low_decode_tps", low["repro_cmd"])
        kv = clusters["kv_rollback_spike"]
        self.assertEqual(kv["count"], 1)
        self.assertEqual(kv["level_name"], "Component property")

    def test_ingest_human_output_lists_clusters(self) -> None:
        res = self.run_cli(["ingest", "--rsi-db", str(self.db), "--days", "7"])
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertIn("tir_bypass_burst", res.stdout)
        self.assertIn("low_decode_tps", res.stdout)
        self.assertIn("L2", res.stdout)
        self.assertNotIn("t-old-bypass", res.stdout)

    def test_packet_success_captures_evidence_and_head_sha(self) -> None:
        out_dir = self.tmp / "packet-ok"
        cmd = f"{shlex.quote(sys.executable)} -c \"print('evidence-ok')\""
        res = self.run_cli(
            [
                "packet",
                "--title",
                "Successful reproduction",
                "--repro-cmd",
                cmd,
                "--out",
                str(out_dir),
                "--cwd",
                str(REPO_ROOT),
                "--max-output",
                "4096",
            ]
        )
        self.assertEqual(res.returncode, 0, res.stderr)
        evidence_path = out_dir / "evidence.json"
        markdown_path = out_dir / "PR_EVIDENCE.md"
        self.assertTrue(evidence_path.exists())
        self.assertTrue(markdown_path.exists())
        evidence = json.loads(evidence_path.read_text(encoding="utf-8"))
        self.assertEqual(evidence["title"], "Successful reproduction")
        self.assertEqual(evidence["repro_cmd"], cmd)
        self.assertEqual(evidence["exit_code"], 0)
        self.assertTrue(evidence["passed"])
        self.assertFalse(evidence["timed_out"])
        self.assertIn("evidence-ok", evidence["stdout"])
        self.assertEqual(evidence["cwd"], str(REPO_ROOT))
        self.assertTrue(evidence["timestamp"].endswith("Z"))
        self.assertNotEqual(evidence["git_head_sha"], "unknown")
        self.assertEqual(len(evidence["git_head_sha"]), 40)
        markdown = markdown_path.read_text(encoding="utf-8")
        self.assertIn("Successful reproduction", markdown)
        self.assertIn(cmd, markdown)
        self.assertIn("evidence-ok", markdown)
        self.assertIn("PASS", markdown)

    def test_packet_failure_records_exit_code_and_bounds_output(self) -> None:
        out_dir = self.tmp / "packet-fail"
        script = (
            "import sys; sys.stdout.write('x' * 5000); "
            "sys.stderr.write('err' * 500); sys.exit(7)"
        )
        cmd = f"{shlex.quote(sys.executable)} -c \"{script}\""
        res = self.run_cli(
            [
                "packet",
                "--title",
                "Failing reproduction",
                "--repro-cmd",
                cmd,
                "--out",
                str(out_dir),
                "--cwd",
                str(REPO_ROOT),
                "--max-output",
                "64",
            ]
        )
        self.assertEqual(res.returncode, 0, res.stderr)
        evidence = json.loads(
            (out_dir / "evidence.json").read_text(encoding="utf-8")
        )
        self.assertEqual(evidence["exit_code"], 7)
        self.assertFalse(evidence["passed"])
        self.assertIn("truncated", evidence["stdout"])
        self.assertIn("truncated", evidence["stderr"])
        self.assertLess(len(evidence["stdout"].encode("utf-8")), 200)
        self.assertLess(len(evidence["stderr"].encode("utf-8")), 200)
        markdown = (out_dir / "PR_EVIDENCE.md").read_text(encoding="utf-8")
        self.assertIn("FAIL", markdown)
        self.assertIn("Failing reproduction", markdown)

    def test_check_recurrence_zero_returns_pass_exit_zero(self) -> None:
        since = iso_utc(self.now - dt.timedelta(days=7))
        res = self.run_cli(
            [
                "check-recurrence",
                "--rsi-db",
                str(self.db),
                "--tag",
                "tir_error_retry",
                "--since",
                since,
            ]
        )
        self.assertEqual(res.returncode, 0, res.stdout + res.stderr)
        self.assertIn("PASS", res.stdout)
        self.assertIn("0 recurrences", res.stdout)
        self.assertNotIn("t-old-error", res.stdout)

    def test_check_recurrence_nonzero_lists_matching_turns_and_fails(self) -> None:
        since = iso_utc(self.now - dt.timedelta(days=7))
        res = self.run_cli(
            [
                "check-recurrence",
                "--rsi-db",
                str(self.db),
                "--tag",
                "tir_bypass_burst",
                "--since",
                since,
            ]
        )
        self.assertEqual(res.returncode, 1, res.stdout + res.stderr)
        self.assertIn("FAIL", res.stdout)
        self.assertIn("t-recent-1", res.stdout)
        self.assertIn("t-recent-2", res.stdout)
        self.assertNotIn("t-old-bypass", res.stdout)
        self.assertIn("2 time(s)", res.stdout)

    def test_triage_commands_do_not_mutate_rsi_db(self) -> None:
        before = self.db.read_bytes()
        since = iso_utc(self.now - dt.timedelta(days=7))
        self.run_cli(["ingest", "--rsi-db", str(self.db), "--days", "7"])
        self.run_cli(
            [
                "check-recurrence",
                "--rsi-db",
                str(self.db),
                "--tag",
                "tir_bypass_burst",
                "--since",
                since,
            ]
        )
        self.assertEqual(self.db.read_bytes(), before)

    def test_parse_iso_and_bound_text_helpers(self) -> None:
        parsed = triage_loop.parse_iso_utc("2026-12-15T12:00:00Z")
        assert parsed is not None
        self.assertEqual(triage_loop.format_iso_utc(parsed), "2026-12-15T12:00:00Z")
        self.assertIsNone(triage_loop.parse_iso_utc("not-a-date"))
        bounded = triage_loop.bound_text("abcdef" * 100, 16)
        self.assertIn("truncated", bounded)
        self.assertTrue(bounded.startswith("abcdef"))


if __name__ == "__main__":
    unittest.main()
