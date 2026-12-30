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
# --repro-cmd goes through the system shell, and cmd.exe does not know single quotes.
PYTHON = (
    subprocess.list2cmdline([sys.executable])
    if os.name == "nt"
    else shlex.quote(sys.executable)
)
sys.path.insert(0, str(SCRIPT_DIR))

import triage_loop  # noqa: E402
import coevolution_router as cr  # noqa: E402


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
        cmd = f"{PYTHON} -c \"print('evidence-ok')\""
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
        cmd = f"{PYTHON} -c \"{script}\""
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


def build_audit_db(path: Path) -> None:
    """Create a small audit.db fixture with actionable failure rows."""
    conn = sqlite3.connect(str(path))
    conn.execute(
        """
        CREATE TABLE audit_log (
            id TEXT PRIMARY KEY,
            ts TEXT NOT NULL,
            session_id TEXT,
            kind TEXT NOT NULL,
            summary TEXT,
            decision TEXT,
            ok INTEGER,
            output_preview TEXT
        )
        """
    )
    now = iso_utc(dt.datetime.now(dt.timezone.utc))
    rows = []
    for i in range(5):
        rows.append(
            (
                f"audit-fs-{i}",
                now,
                "sess-1",
                "fs_inspect",
                f"fs_inspect read /home/modesty-owner/project/module_{i}.py",
                "auto",
                0,
                f"failed to read /home/modesty-owner/project/module_{i}.py",
            )
        )
    for i, timeout in enumerate((180, 120, 90, 60)):
        rows.append(
            (
                f"audit-exec-{i}",
                now,
                "sess-1",
                "exec_command",
                f"Exec: cargo test --package modesty-core -- test_{i}",
                "auto",
                0,
                f"command timed out after {timeout}s",
            )
        )
    conn.executemany(
        "INSERT INTO audit_log (id, ts, session_id, kind, summary, decision, ok, output_preview) "
        "VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        rows,
    )
    conn.commit()
    conn.close()


class ProposalRoutingTests(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.tmp = Path(self._tmp.name)
        self.audit_db = self.tmp / "audit.db"
        build_audit_db(self.audit_db)
        self.out_dir = self.tmp / "out"
        self.out_dir.mkdir()

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def test_normalize_error_signature_strips_volatile_fragments(self) -> None:
        a = cr.normalize_error_signature(
            "exec_command", "command timed out after 120s"
        )
        b = cr.normalize_error_signature(
            "exec_command", "command timed out after 45s"
        )
        self.assertEqual(a, b)
        self.assertTrue(a.startswith("exec_command:"))

        paths = [
            cr.normalize_error_signature(
                "fs_inspect", f"failed to read /home/modesty-owner/a/file_{i}.py:12"
            )
            for i in range(3)
        ]
        self.assertEqual(len(set(paths)), 1)
        self.assertNotEqual(
            cr.normalize_error_signature("fs_inspect", "failed to read x"),
            cr.normalize_error_signature("read_file", "failed to read x"),
        )
        uuids = [
            cr.normalize_error_signature(
                "plugin_tool", "RPC failed for id 'a1b2c3d4-1111-2222-3333-444455556666'"
            ),
            cr.normalize_error_signature(
                "plugin_tool", "RPC failed for id 'ffffffff-aaaa-bbbb-cccc-000011112222'"
            ),
        ]
        self.assertEqual(len(set(uuids)), 1)

    def test_router_dedupes_failures_into_two_proposals(self) -> None:
        summary = cr.route_coevolution(
            input_jsonl=None,
            rsi_db=self.tmp / "missing-rsi.db",
            audit_db=self.audit_db,
            dream_journal=self.tmp / "missing-journal.md",
            melange_dir=self.tmp / "missing-melange",
            scopes_toml=self.tmp / "missing-scopes.toml",
            out_dir=self.out_dir,
            dry_run=False,
        )
        self.assertEqual(summary["queues"]["harness_proposals"]["count"], 2)
        proposal_files = sorted((self.out_dir / "proposals").glob("prop_*.json"))
        self.assertEqual(len(proposal_files), 2)

        proposals = {
            json.loads(p.read_text(encoding="utf-8"))["title"]: json.loads(
                p.read_text(encoding="utf-8")
            )
            for p in proposal_files
        }
        fs_prop = proposals["Audit auto in `fs_inspect`"]
        exec_prop = proposals["Audit auto in `exec_command`"]
        self.assertEqual(fs_prop["signal_count"], 5)
        self.assertEqual(exec_prop["signal_count"], 4)
        self.assertEqual(len(fs_prop["sample_traces"]), 3)
        self.assertEqual(len(exec_prop["sample_traces"]), 3)
        self.assertIn("sample_trace", fs_prop)


class StalePruneTests(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.tmp = Path(self._tmp.name)
        self.proposals = self.tmp / "proposals"
        self.proposals.mkdir()
        self.now = dt.datetime.now(dt.timezone.utc)

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def write(self, name: str, payload: dict) -> Path:
        path = self.proposals / name
        path.write_text(json.dumps(payload), encoding="utf-8")
        return path

    def test_prune_archives_old_auto_props_only(self) -> None:
        old_ts = (self.now - dt.timedelta(days=10)).timestamp()
        fresh_ts = (self.now - dt.timedelta(days=1)).timestamp()
        old_at = iso_utc(self.now - dt.timedelta(days=10))
        self.write("prop_old.json", {"id": "prop_old", "status": "pending", "last_seen_ts": old_ts})
        self.write("prop_fresh.json", {"id": "prop_fresh", "status": "pending", "last_seen_ts": fresh_ts})
        self.write(
            "prop_iso_old.json",
            {"id": "prop_iso_old", "status": "pending", "updated_at": old_at},
        )
        self.write(
            "rsi-order-unverified_mutation.json",
            {
                "id": "rsi-order-unverified_mutation",
                "layer": "orders_refinement",
                "status": "pending",
                "created_at": old_at,
            },
        )
        self.write(
            "verified_abc123.json",
            {"id": "verified_abc123", "status": "applied", "created_at": old_at},
        )

        moved = cr.prune_stale_proposals(self.proposals, max_age_days=7)
        self.assertEqual(moved, 2)
        remaining = {p.name for p in self.proposals.glob("*.json")}
        self.assertEqual(
            remaining,
            {
                "prop_fresh.json",
                "rsi-order-unverified_mutation.json",
                "verified_abc123.json",
            },
        )
        archived = {p.name for p in (self.proposals / "archive").glob("*.json")}
        self.assertEqual(archived, {"prop_old.json", "prop_iso_old.json"})

    def test_prune_cli_flag_archives_and_reports(self) -> None:
        old_ts = (self.now - dt.timedelta(days=10)).timestamp()
        self.write("prop_old.json", {"id": "prop_old", "status": "pending", "last_seen_ts": old_ts})
        self.write(
            "rsi-order-keep.json",
            {"id": "rsi-order-keep", "layer": "orders_refinement", "status": "pending", "created_at": iso_utc(self.now - dt.timedelta(days=30))},
        )
        res = subprocess.run(
            [
                sys.executable,
                str(SCRIPT_DIR / "coevolution_router.py"),
                "--prune-stale",
                "--out-dir",
                str(self.tmp),
                "--stale-days",
                "7",
                "--json",
            ],
            cwd=str(REPO_ROOT),
            capture_output=True,
            text=True,
            timeout=60,
            check=False,
        )
        self.assertEqual(res.returncode, 0, res.stderr)
        payload = json.loads(res.stdout)
        self.assertEqual(payload["archived"], 1)
        self.assertTrue((self.proposals / "rsi-order-keep.json").exists())
        self.assertTrue((self.proposals / "archive" / "prop_old.json").exists())


class DigestTests(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.tmp = Path(self._tmp.name)
        self.proposals = self.tmp / "proposals"
        self.proposals.mkdir()
        self.now = dt.datetime.now(dt.timezone.utc)

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def write(self, name: str, payload: dict) -> None:
        (self.proposals / name).write_text(json.dumps(payload), encoding="utf-8")

    def build_fixture(self) -> None:
        fresh_ts = (self.now - dt.timedelta(hours=2)).timestamp()
        old_ts = (self.now - dt.timedelta(days=20)).timestamp()
        self.write(
            "rsi-order-unverified_mutation.json",
            {
                "id": "rsi-order-unverified_mutation",
                "layer": "orders_refinement",
                "status": "pending",
                "title": "Order Refinement: Require verification after edits",
                "signal_count": 3,
                "suggested_order_line": "Always run a compile check after edits.",
                "created_at": iso_utc(self.now - dt.timedelta(days=1)),
            },
        )
        self.write(
            "rsi-order-user_corrected_next.json",
            {
                "id": "rsi-order-user_corrected_next",
                "layer": "orders_refinement",
                "status": "pending",
                "title": "Order Refinement: Stop repeating corrected steps",
                "signal_count": 2,
                "created_at": iso_utc(self.now - dt.timedelta(hours=5)),
            },
        )
        self.write(
            "layer-order-extra.json",
            {
                "id": "layer-order-extra",
                "layer": "orders_refinement",
                "status": "pending",
                "title": "Order Refinement: Extra layer tagged proposal",
                "signal_count": 1,
                "created_at": iso_utc(self.now - dt.timedelta(hours=3)),
            },
        )
        for i, signals in enumerate((2, 3, 1)):
            self.write(
                f"prop_exec_{i}.json",
                {
                    "id": f"prop_exec_{i}",
                    "title": "Audit auto in `exec_command`",
                    "root_cause": (
                        "Repeated audit log `exec_command` (auto, ok=0): "
                        f"command timed out after {60 + i * 30}s"
                    ),
                    "suggested_layer": "modesty_harness",
                    "signal_count": signals,
                    "status": "pending",
                    "source_signals": ["audit_auto"],
                    "last_seen_ts": fresh_ts - i * 3600,
                },
            )
        for i in range(2):
            self.write(
                f"prop_fs_{i}.json",
                {
                    "id": f"prop_fs_{i}",
                    "title": "TIR tool failure in `fs_inspect`",
                    "root_cause": (
                        "Recurring TIR hop error in `fs_inspect`: "
                        f"fs_inspect(read_lines /home/modesty-owner/proj/file_{i}.py)"
                    ),
                    "suggested_layer": "tir_kernel",
                    "signal_count": 2,
                    "status": "pending",
                    "source_signals": ["tir_hop_error"],
                    "last_seen_ts": fresh_ts,
                },
            )
        self.write(
            "prop_stale_web.json",
            {
                "id": "prop_stale_web",
                "title": "Audit auto in `web_search`",
                "root_cause": "Repeated audit log `web_search` (auto, ok=0): timeout",
                "suggested_layer": "modesty_harness",
                "signal_count": 4,
                "status": "pending",
                "source_signals": ["audit_auto"],
                "last_seen_ts": old_ts,
            },
        )
        self.write(
            "verified_abc.json",
            {
                "id": "verified_abc",
                "status": "applied",
                "created_at": iso_utc(self.now - dt.timedelta(days=2)),
                "applied_at": iso_utc(self.now - dt.timedelta(days=2)),
            },
        )

    def test_digest_json_separates_human_clusters_and_stale(self) -> None:
        self.build_fixture()
        res = subprocess.run(
            [
                sys.executable,
                str(SCRIPT_DIR / "triage_loop.py"),
                "digest",
                "--proposals-dir",
                str(self.proposals),
                "--top",
                "5",
                "--stale-days",
                "7",
                "--json",
            ],
            cwd=str(REPO_ROOT),
            capture_output=True,
            text=True,
            timeout=60,
            check=False,
        )
        self.assertEqual(res.returncode, 0, res.stderr)
        payload = json.loads(res.stdout)
        self.assertEqual(payload["files_scanned"], 10)
        self.assertEqual(payload["invalid_json_files"], 0)
        human_titles = {h["title"] for h in payload["actionable_human_proposals"]}
        self.assertEqual(
            human_titles,
            {
                "Order Refinement: Require verification after edits",
                "Order Refinement: Stop repeating corrected steps",
                "Order Refinement: Extra layer tagged proposal",
            },
        )
        clusters = {c["title"]: c for c in payload["error_clusters"]}
        self.assertEqual(payload["error_cluster_total"], 3)
        exec_cluster = clusters["Audit auto in `exec_command`"]
        self.assertEqual(exec_cluster["duplicate_file_count"], 3)
        self.assertEqual(exec_cluster["signal_count"], 6)
        self.assertEqual(exec_cluster["target"]["level"], "L2")
        fs_cluster = clusters["TIR tool failure in `fs_inspect`"]
        self.assertEqual(fs_cluster["duplicate_file_count"], 2)
        self.assertEqual(fs_cluster["signal_count"], 4)
        self.assertEqual(fs_cluster["target"]["level"], "L2")
        self.assertIn("tir_", fs_cluster["target"]["repro_cmd"])
        stale = payload["stale_or_applied"]
        self.assertEqual(stale["applied_count"], 1)
        self.assertEqual(stale["stale_count"], 1)
        self.assertEqual(stale["count"], 2)

    def test_digest_plain_output_and_read_only(self) -> None:
        self.build_fixture()
        before = {p.name: p.read_bytes() for p in self.proposals.iterdir()}
        res = subprocess.run(
            [
                sys.executable,
                str(SCRIPT_DIR / "triage_loop.py"),
                "digest",
                "--proposals-dir",
                str(self.proposals),
                "--top",
                "3",
            ],
            cwd=str(REPO_ROOT),
            capture_output=True,
            text=True,
            timeout=60,
            check=False,
        )
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertIn("Morning Desk digest", res.stdout)
        self.assertIn("ACTIONABLE HUMAN / ORDER PROPOSALS (3)", res.stdout)
        self.assertIn("Order Refinement: Require verification after edits", res.stdout)
        self.assertIn("DEDUPLICATED ERROR CLUSTERS", res.stdout)
        self.assertIn("Audit auto in `exec_command`", res.stdout)
        self.assertIn("STALE / ALREADY APPLIED: 2", res.stdout)
        after = {p.name: p.read_bytes() for p in self.proposals.iterdir()}
        self.assertEqual(before, after)

    def test_digest_top_limits_cluster_listing(self) -> None:
        self.build_fixture()
        res = subprocess.run(
            [
                sys.executable,
                str(SCRIPT_DIR / "triage_loop.py"),
                "digest",
                "--proposals-dir",
                str(self.proposals),
                "--top",
                "1",
                "--json",
            ],
            cwd=str(REPO_ROOT),
            capture_output=True,
            text=True,
            timeout=60,
            check=False,
        )
        self.assertEqual(res.returncode, 0, res.stderr)
        payload = json.loads(res.stdout)
        self.assertEqual(len(payload["error_clusters"]), 1)
        self.assertEqual(payload["error_clusters"][0]["title"], "Audit auto in `exec_command`")
        self.assertEqual(payload["error_cluster_total"], 3)
        self.assertEqual(payload["error_file_count"], 6)


if __name__ == "__main__":
    unittest.main()
