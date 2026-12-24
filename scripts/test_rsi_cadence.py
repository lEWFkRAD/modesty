#!/usr/bin/env python3
"""Unit and integration tests for scripts/rsi_cadence.py."""
from __future__ import annotations

import fcntl
import hashlib
import json
import os
import sqlite3
import subprocess
import sys
import tempfile
import unittest
from datetime import datetime, timezone
from pathlib import Path
from unittest import mock

SCRIPTS_DIR = Path(__file__).resolve().parent
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

import rsi_cadence  # noqa: E402


def _sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def _create_sample_rsi_db(db_path: Path) -> None:
    now_iso = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    conn = sqlite3.connect(str(db_path))
    try:
        conn.execute(
            """
            CREATE TABLE IF NOT EXISTS turns (
                id TEXT PRIMARY KEY,
                ts TEXT NOT NULL,
                session_id TEXT NOT NULL,
                model TEXT NOT NULL,
                prompt_preview TEXT NOT NULL,
                response_preview TEXT NOT NULL,
                prompt_tokens INTEGER NOT NULL,
                completion_tokens INTEGER NOT NULL,
                context_tokens INTEGER NOT NULL DEFAULT 0,
                peak_prompt_tokens INTEGER NOT NULL DEFAULT 0,
                cached_prompt_tokens INTEGER NOT NULL DEFAULT 0,
                cache_tracked INTEGER NOT NULL DEFAULT 1,
                reasoning_tokens INTEGER NOT NULL DEFAULT 0,
                decode_tok_s REAL NOT NULL,
                tir_hops TEXT NOT NULL,
                kv_rollbacks INTEGER NOT NULL,
                kv_tokens_reclaimed INTEGER NOT NULL,
                kv_folds INTEGER NOT NULL,
                kv_tokens_saved INTEGER NOT NULL,
                outer_kv_tokens_saved INTEGER NOT NULL DEFAULT 0,
                client_tool_calls INTEGER NOT NULL,
                tir_bypass_candidates INTEGER NOT NULL DEFAULT -1,
                verified_diff_applied INTEGER NOT NULL,
                feedback TEXT,
                anomaly_tags TEXT NOT NULL DEFAULT '[]',
                anomalies_classified INTEGER NOT NULL DEFAULT 1,
                scope TEXT NOT NULL DEFAULT 'default',
                exportable INTEGER NOT NULL DEFAULT 1,
                outcome_status TEXT NOT NULL DEFAULT 'success',
                tool_error_count INTEGER NOT NULL DEFAULT 0,
                tool_recovery_count INTEGER NOT NULL DEFAULT 0,
                verify_cmd_passed INTEGER NOT NULL DEFAULT -1,
                user_corrected_next INTEGER NOT NULL DEFAULT 0,
                turn_wall_ms INTEGER NOT NULL DEFAULT 0
            )
            """
        )
        rows = [
            (
                "turn-1",
                now_iso,
                "sess-1",
                "glimmer-1.5-abliterated",
                "Check crates/modesty-core",
                "Checked crates/modesty-core.",
                200,
                140,
                105.0,
                "[]",
                0,
                0,
                0,
                0,
                10,
                10,
                0,
                None,
                '["tir_bypass_burst"]',
                1,
                "default",
                1,
                "success",
            ),
            (
                "turn-2",
                now_iso,
                "sess-1",
                "glimmer-1.5-abliterated",
                "Edit file",
                "Done.",
                220,
                120,
                110.0,
                "[]",
                0,
                0,
                0,
                0,
                2,
                0,
                0,
                None,
                '["unverified_mutation"]',
                1,
                "default",
                1,
                "success",
            ),
            (
                "turn-private",
                now_iso,
                "sess-acct",
                "glimmer-1.5-abliterated",
                "Confidential tax ledger 123-45-6789",
                "Ledger updated.",
                180,
                110,
                95.0,
                "[]",
                0,
                0,
                0,
                0,
                1,
                0,
                0,
                None,
                '["unverified_mutation"]',
                1,
                "accounting",
                0,
                "success",
            ),
        ]
        conn.executemany(
            """
            INSERT INTO turns (
                id, ts, session_id, model, prompt_preview, response_preview,
                prompt_tokens, completion_tokens, decode_tok_s, tir_hops,
                kv_rollbacks, kv_tokens_reclaimed, kv_folds, kv_tokens_saved,
                client_tool_calls, tir_bypass_candidates, verified_diff_applied,
                feedback, anomaly_tags, anomalies_classified, scope, exportable,
                outcome_status
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            """,
            rows,
        )
        conn.commit()
    finally:
        conn.close()


class RsiCadenceTests(unittest.TestCase):
    def test_lock_contention_returns_zero_skipped_lock_busy(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            data_dir = Path(tmp)
            lock_path = data_dir / "rsi_cadence.lock"
            report_path = data_dir / "rsi_cadence_report.json"
            existing_report = '{"status": "ok", "marker": "keep"}\n'
            report_path.write_text(existing_report, encoding="utf-8")

            fd = os.open(str(lock_path), os.O_CREAT | os.O_RDWR, 0o600)
            try:
                fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                proc = subprocess.run(
                    [
                        sys.executable,
                        str(SCRIPTS_DIR / "rsi_cadence.py"),
                        "--data-dir",
                        str(data_dir),
                        "--json",
                    ],
                    capture_output=True,
                    text=True,
                    timeout=30,
                    check=False,
                )
            finally:
                fcntl.flock(fd, fcntl.LOCK_UN)
                os.close(fd)

            self.assertEqual(proc.returncode, 0, msg=proc.stderr)
            payload = json.loads(proc.stdout)
            self.assertEqual(payload["status"], "skipped_lock_busy")
            self.assertEqual(report_path.read_text(encoding="utf-8"), existing_report)

    def test_fail_closed_on_malformed_scopes_toml(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            data_dir = Path(tmp)
            (data_dir / "scopes.toml").write_text("[scopes\nbroken = [", encoding="utf-8")
            _create_sample_rsi_db(data_dir / "rsi.db")

            with mock.patch.object(rsi_cadence.subprocess, "run") as mock_run:
                rc, report = rsi_cadence.run_cadence(data_dir=data_dir)

            self.assertNotEqual(rc, 0)
            self.assertEqual(report["status"], "fail_closed")
            self.assertEqual(report["steps"], {})
            mock_run.assert_not_called()
            saved = json.loads((data_dir / "rsi_cadence_report.json").read_text(encoding="utf-8"))
            self.assertEqual(saved["status"], "fail_closed")

    def test_dry_run_writes_no_outputs_and_does_not_mutate_protected_files(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            data_dir = Path(tmp)
            _create_sample_rsi_db(data_dir / "rsi.db")
            (data_dir / "scopes.toml").write_text(
                '[scopes.accounting]\nno_rsi_export = true\n', encoding="utf-8"
            )
            (data_dir / "config.toml").write_text(
                'base_url = "http://127.0.0.1:8010/v1"\nmodel = "glimmer-1.5-abliterated"\ntir_mode = "off"\n',
                encoding="utf-8",
            )
            skills_dir = data_dir / "skills"
            skills_dir.mkdir()
            skill_file = skills_dir / "rsi-learned-routing.md"
            skill_file.write_text("# existing skill\n", encoding="utf-8")
            orders_file = data_dir / "ORDERS.md"
            orders_file.write_text("# General Orders\n", encoding="utf-8")

            skill_hash = _sha256(skill_file)
            orders_hash = _sha256(orders_file)
            rsi_hash = _sha256(data_dir / "rsi.db")

            proc = subprocess.run(
                [
                    sys.executable,
                    str(SCRIPTS_DIR / "rsi_cadence.py"),
                    "--data-dir",
                    str(data_dir),
                    "--dry-run",
                    "--json",
                ],
                capture_output=True,
                text=True,
                timeout=60,
                check=False,
            )

            self.assertEqual(proc.returncode, 0, msg=proc.stderr)
            report = json.loads(proc.stdout)
            self.assertEqual(report["status"], "ok")
            self.assertTrue(report["dry_run"])
            self.assertFalse(report["live_eval"])
            self.assertFalse((data_dir / "rsi_cadence_report.json").exists())
            self.assertFalse((data_dir / "rsi_frontier_queue.jsonl").exists())
            self.assertFalse((data_dir / "rsi_eval_suite.jsonl").exists())
            self.assertFalse((data_dir / "fast_loop_report.json").exists())
            self.assertFalse((data_dir / "proposals").exists())
            self.assertEqual(_sha256(skill_file), skill_hash)
            self.assertEqual(_sha256(orders_file), orders_hash)
            self.assertEqual(_sha256(data_dir / "rsi.db"), rsi_hash)

    def test_custom_data_dir_forwards_all_derived_paths_and_isolates_home(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            data_dir = Path(tmp).resolve()
            _create_sample_rsi_db(data_dir / "rsi.db")
            (data_dir / "scopes.toml").write_text(
                '[scopes.accounting]\nno_rsi_export = true\n', encoding="utf-8"
            )
            (data_dir / "config.toml").write_text(
                'base_url = "http://127.0.0.1:8019/v1"\nmodel = "glimmer-1.5-abliterated"\n',
                encoding="utf-8",
            )

            seen_cmds: list[list[str]] = []

            def fake_run(cmd: list[str], **kwargs) -> subprocess.CompletedProcess[str]:
                seen_cmds.append(list(cmd))
                return subprocess.CompletedProcess(cmd, 0, stdout="{}", stderr="")

            with mock.patch.object(rsi_cadence.subprocess, "run", side_effect=fake_run):
                rc, report = rsi_cadence.run_cadence(data_dir=data_dir)

            self.assertEqual(rc, 0)
            self.assertEqual(report["status"], "ok")
            self.assertEqual(len(seen_cmds), 4)

            router_cmd, fast_cmd, ingest_cmd, digest_cmd = seen_cmds
            self.assertIn("coevolution_router.py", router_cmd[1])
            self.assertEqual(router_cmd[router_cmd.index("--rsi-db") + 1], str(data_dir / "rsi.db"))
            self.assertEqual(router_cmd[router_cmd.index("--audit-db") + 1], str(data_dir / "audit.db"))
            self.assertEqual(
                router_cmd[router_cmd.index("--dream-journal") + 1],
                str(data_dir / "dream-journal.md"),
            )
            self.assertEqual(
                router_cmd[router_cmd.index("--melange-dir") + 1],
                str(data_dir / "melange"),
            )
            self.assertEqual(
                router_cmd[router_cmd.index("--scopes-toml") + 1],
                str(data_dir / "scopes.toml"),
            )
            self.assertEqual(router_cmd[router_cmd.index("--out-dir") + 1], str(data_dir))

            self.assertIn("rsi_fast_loop.py", fast_cmd[1])
            self.assertEqual(
                fast_cmd[fast_cmd.index("--frontier") + 1],
                str(data_dir / "rsi_frontier_queue.jsonl"),
            )
            self.assertEqual(
                fast_cmd[fast_cmd.index("--proposals-dir") + 1],
                str(data_dir / "proposals"),
            )
            self.assertEqual(
                fast_cmd[fast_cmd.index("--suite") + 1],
                str(data_dir / "rsi_eval_suite.jsonl"),
            )
            self.assertEqual(
                fast_cmd[fast_cmd.index("--scopes-toml") + 1],
                str(data_dir / "scopes.toml"),
            )
            self.assertEqual(
                fast_cmd[fast_cmd.index("--skill-target") + 1],
                str(data_dir / "skills" / "rsi-learned-routing.md"),
            )
            self.assertEqual(
                fast_cmd[fast_cmd.index("--report") + 1],
                str(data_dir / "fast_loop_report.json"),
            )
            self.assertEqual(fast_cmd[fast_cmd.index("--base-url") + 1], "http://127.0.0.1:8019")
            self.assertEqual(fast_cmd[fast_cmd.index("--model") + 1], "glimmer-1.5-abliterated")
            self.assertEqual(report["tir_mode"], "kernel_merge")
            # Each script is handed the custom config under whichever flag it accepts, so it
            # never falls back to the live ~/.modesty/config.toml.
            for cmd in (router_cmd, fast_cmd):
                flag = "--config-toml" if "--config-toml" in cmd else "--config"
                self.assertEqual(cmd[cmd.index(flag) + 1], str(data_dir / "config.toml"))
                if "--tir-mode" in cmd:
                    self.assertEqual(cmd[cmd.index("--tir-mode") + 1], "kernel_merge")
            self.assertNotIn("--live-eval", fast_cmd)

            self.assertIn("triage_loop.py", ingest_cmd[1])
            self.assertEqual(ingest_cmd[2], "ingest")
            self.assertEqual(ingest_cmd[ingest_cmd.index("--rsi-db") + 1], str(data_dir / "rsi.db"))
            self.assertEqual(ingest_cmd[ingest_cmd.index("--days") + 1], "7")
            if rsi_cadence._script_supports_flag(SCRIPTS_DIR / "triage_loop.py", "--scopes-toml"):
                self.assertEqual(ingest_cmd[ingest_cmd.index("--scopes-toml") + 1], str(data_dir / "scopes.toml"))
                self.assertEqual(digest_cmd[digest_cmd.index("--scopes-toml") + 1], str(data_dir / "scopes.toml"))
            if rsi_cadence._script_supports_flag(SCRIPTS_DIR / "triage_loop.py", "--config-toml"):
                self.assertEqual(ingest_cmd[ingest_cmd.index("--config-toml") + 1], str(data_dir / "config.toml"))
            if rsi_cadence._script_supports_flag(SCRIPTS_DIR / "triage_loop.py", "--tir-mode"):
                self.assertEqual(ingest_cmd[ingest_cmd.index("--tir-mode") + 1], "kernel_merge")

            self.assertIn("triage_loop.py", digest_cmd[1])
            self.assertEqual(digest_cmd[2], "digest")
            self.assertEqual(
                digest_cmd[digest_cmd.index("--proposals-dir") + 1],
                str(data_dir / "proposals"),
            )
            self.assertEqual(digest_cmd[digest_cmd.index("--top") + 1], "5")

            # Also verify explicit tir_mode = "off" in config.toml is honored
            (data_dir / "config.toml").write_text(
                'base_url = "http://127.0.0.1:8010/v1"\nmodel = "glimmer-1.5-abliterated"\ntir_mode = "off"\n',
                encoding="utf-8",
            )
            seen_cmds.clear()
            with mock.patch.object(rsi_cadence.subprocess, "run", side_effect=fake_run):
                rc_off, report_off = rsi_cadence.run_cadence(data_dir=data_dir)
            self.assertEqual(rc_off, 0)
            self.assertEqual(report_off["tir_mode"], "off")
            for cmd in seen_cmds[:2]:
                if "--tir-mode" in cmd:
                    self.assertEqual(cmd[cmd.index("--tir-mode") + 1], "off")

            # Verify no forwarded path points to live ~/.modesty
            live_modesty = str(Path.home() / ".modesty")
            for cmd in seen_cmds:
                for arg in cmd:
                    self.assertFalse(
                        arg.startswith(live_modesty),
                        f"leaked live ~/.modesty path in {cmd}: {arg}",
                    )

    def test_end_to_end_pipeline_leaves_skills_orders_and_rsidb_unmutated(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            data_dir = Path(tmp).resolve()
            _create_sample_rsi_db(data_dir / "rsi.db")
            (data_dir / "scopes.toml").write_text(
                '[scopes.accounting]\nno_rsi_export = true\n', encoding="utf-8"
            )
            (data_dir / "config.toml").write_text(
                'base_url = "http://127.0.0.1:8010/v1"\nmodel = "glimmer-1.5-abliterated"\n',
                encoding="utf-8",
            )
            skills_dir = data_dir / "skills"
            skills_dir.mkdir()
            skill_file = skills_dir / "rsi-learned-routing.md"
            skill_file.write_text("# Keep untouched\n", encoding="utf-8")
            orders_file = data_dir / "ORDERS.md"
            orders_file.write_text("# General Orders\n", encoding="utf-8")

            skill_hash = _sha256(skill_file)
            orders_hash = _sha256(orders_file)
            rsi_hash = _sha256(data_dir / "rsi.db")

            proc = subprocess.run(
                [
                    sys.executable,
                    str(SCRIPTS_DIR / "rsi_cadence.py"),
                    "--data-dir",
                    str(data_dir),
                    "--json",
                ],
                capture_output=True,
                text=True,
                timeout=60,
                check=False,
            )

            self.assertEqual(proc.returncode, 0, msg=proc.stderr)
            report = json.loads(proc.stdout)
            self.assertEqual(report["status"], "ok")
            self.assertFalse(report["live_eval"])
            self.assertEqual(report["steps"]["rsi_fast_loop"]["gate_mode"], "offline_preflight")
            self.assertGreaterEqual(report["steps"]["triage_ingest"]["cluster_count"], 1)
            self.assertTrue((data_dir / "rsi_cadence_report.json").is_file())
            saved = json.loads((data_dir / "rsi_cadence_report.json").read_text(encoding="utf-8"))
            self.assertEqual(saved["status"], "ok")

            # Verify zero mutation of skills/, ORDERS.md, and rsi.db
            self.assertEqual(_sha256(skill_file), skill_hash)
            self.assertEqual(_sha256(orders_file), orders_hash)
            self.assertEqual(_sha256(data_dir / "rsi.db"), rsi_hash)
            # Verify accounting PII row was excluded from frontier queue
            frontier_text = (data_dir / "rsi_frontier_queue.jsonl").read_text(encoding="utf-8")
            self.assertNotIn("123-45-6789", frontier_text)
            self.assertNotIn("turn-private", frontier_text)

    def test_exportable_zero_and_custom_no_rsi_export_scope_excluded_across_pipeline(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            data_dir = Path(tmp).resolve()
            now_iso = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
            (data_dir / "scopes.toml").write_text(
                '[scopes.medical]\nno_rsi_export = true\n',
                encoding="utf-8",
            )
            (data_dir / "config.toml").write_text(
                'base_url = "http://127.0.0.1:8010/v1"\nmodel = "glimmer-1.5-abliterated"\ntir_mode = "off"\n',
                encoding="utf-8",
            )
            db_path = data_dir / "rsi.db"
            _create_sample_rsi_db(db_path)
            conn = sqlite3.connect(str(db_path))
            try:
                # Replace default rows with controlled public + exportable=0 + custom medical scope rows
                conn.execute("DELETE FROM turns")
                rows = [
                    (
                        "turn-public-ok",
                        now_iso,
                        "sess-pub",
                        "glimmer-1.5-abliterated",
                        "Refactor crates/modesty-core watchstander",
                        "Updated crates/modesty-core watchstander.",
                        200,
                        140,
                        105.0,
                        "[]",
                        0,
                        0,
                        0,
                        0,
                        2,
                        0,
                        0,
                        None,
                        '["unverified_mutation"]',
                        1,
                        "default",
                        1,
                        "success",
                    ),
                    (
                        "turn-exportable-zero",
                        now_iso,
                        "sess-exp0",
                        "glimmer-1.5-abliterated",
                        "SECRET_EXPORTABLE_ZERO_MARKER_9911 private note",
                        "Handled SECRET_EXPORTABLE_ZERO_MARKER_9911",
                        200,
                        140,
                        105.0,
                        "[]",
                        0,
                        0,
                        0,
                        0,
                        2,
                        0,
                        0,
                        "bad",
                        '["feedback_bad"]',
                        1,
                        "default",
                        0,
                        "failed",
                    ),
                    (
                        "turn-medical-scope",
                        now_iso,
                        "sess-med",
                        "glimmer-1.5-abliterated",
                        "CONFIDENTIAL_MEDICAL_MARKER_8822 diagnosis review",
                        "Reviewed CONFIDENTIAL_MEDICAL_MARKER_8822",
                        200,
                        140,
                        105.0,
                        "[]",
                        0,
                        0,
                        0,
                        0,
                        2,
                        0,
                        0,
                        "bad",
                        '["feedback_bad"]',
                        1,
                        "medical",
                        1,
                        "failed",
                    ),
                ]
                conn.executemany(
                    """
                    INSERT INTO turns (
                        id, ts, session_id, model, prompt_preview, response_preview,
                        prompt_tokens, completion_tokens, decode_tok_s, tir_hops,
                        kv_rollbacks, kv_tokens_reclaimed, kv_folds, kv_tokens_saved,
                        client_tool_calls, tir_bypass_candidates, verified_diff_applied,
                        feedback, anomaly_tags, anomalies_classified, scope, exportable,
                        outcome_status
                    ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                    """,
                    rows,
                )
                conn.commit()
            finally:
                conn.close()

            proc = subprocess.run(
                [
                    sys.executable,
                    str(SCRIPTS_DIR / "rsi_cadence.py"),
                    "--data-dir",
                    str(data_dir),
                    "--json",
                ],
                capture_output=True,
                text=True,
                timeout=60,
                check=False,
            )
            self.assertEqual(proc.returncode, 0, msg=proc.stderr)
            report = json.loads(proc.stdout)
            self.assertEqual(report["status"], "ok")
            self.assertEqual(report["tir_mode"], "off")
            self.assertGreaterEqual(report["steps"]["coevolution_router"]["skipped_pii_rows"], 2)
            if rsi_cadence._script_supports_flag(SCRIPTS_DIR / "triage_loop.py", "--scopes-toml"):
                top_tag_names = {t["tag"] for t in report["steps"]["triage_ingest"]["top_tags"]}
                self.assertNotIn("feedback_bad", top_tag_names)

            forbidden = (
                "SECRET_EXPORTABLE_ZERO_MARKER_9911",
                "CONFIDENTIAL_MEDICAL_MARKER_8822",
                "turn-exportable-zero",
                "turn-medical-scope",
            )

            # Check proposals/, rsi_frontier_queue.jsonl, rsi_eval_suite.jsonl, rsi_cadence_report.json
            artifacts: list[Path] = [
                data_dir / "rsi_frontier_queue.jsonl",
                data_dir / "rsi_eval_suite.jsonl",
                data_dir / "rsi_cadence_report.json",
            ]
            proposals_dir = data_dir / "proposals"
            if proposals_dir.is_dir():
                artifacts.extend(p for p in proposals_dir.rglob("*") if p.is_file())

            for artifact in artifacts:
                content = artifact.read_text(encoding="utf-8", errors="replace")
                for marker in forbidden:
                    self.assertNotIn(
                        marker,
                        content,
                        f"private marker {marker!r} leaked into {artifact}",
                    )


if __name__ == "__main__":
    unittest.main()
